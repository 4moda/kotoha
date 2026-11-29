//! Test doubles shared by the integration tests. The real OS keychain is never touched.

#![allow(dead_code, clippy::expect_used, clippy::unwrap_used)]

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use kotoha_app_lib::secrets::{AppSecretStore, KeychainBackend, KeychainError};
use kotoha_app_lib::state::AppState;

static TEMP_DIR_SEQ: AtomicU64 = AtomicU64::new(0);

/// Creates a fresh, empty directory under the system temp dir that no other call (in this or
/// any other test process) can obtain. Uniqueness comes from the process id plus a process-wide
/// counter, and `create_dir` fails when the directory already exists, so two parallel tests can
/// never share a data directory (clock-based names collide on coarse Windows clocks).
pub fn unique_temp_dir(prefix: &str) -> PathBuf {
    loop {
        let seq = TEMP_DIR_SEQ.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!("{prefix}_{}_{seq}", std::process::id()));
        let created = std::fs::create_dir(&dir);
        if matches!(&created, Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists) {
            continue;
        }
        created.expect("the unique test directory can be created");
        return dir;
    }
}

/// In-memory stand-in for the OS keychain. Clones of the `Arc` share the entries, so a second
/// `AppState` built on the same fake behaves like a restart with a persistent keychain.
#[derive(Default)]
pub struct FakeKeychain {
    entries: Mutex<HashMap<String, String>>,
    unavailable: AtomicBool,
    /// Writes (set / delete) that still succeed; `usize::MAX` means unlimited.
    write_budget: AtomicUsize,
    /// Per-entry write budgets: writes to the entry succeed this many more times, then fail.
    key_write_budgets: Mutex<HashMap<String, usize>>,
}

impl FakeKeychain {
    pub fn new() -> Arc<Self> {
        let fake = Self::default();
        fake.write_budget.store(usize::MAX, Ordering::SeqCst);
        Arc::new(fake)
    }

    /// A keychain that reports itself unavailable (e.g. Linux without a Secret Service).
    pub fn unavailable() -> Arc<Self> {
        let fake = Self::new();
        fake.unavailable.store(true, Ordering::SeqCst);
        fake
    }

    /// Lets only `n` more writes succeed; later writes fail.
    pub fn fail_writes_after(&self, n: usize) {
        self.write_budget.store(n, Ordering::SeqCst);
    }

    /// Lets only `n` more writes (set / delete) to the entry `key` succeed; later writes to it
    /// fail while other entries keep working.
    pub fn fail_writes_to_after(&self, key: &str, n: usize) {
        self.key_write_budgets
            .lock()
            .unwrap()
            .insert(key.to_owned(), n);
    }

    pub fn get_raw(&self, key: &str) -> Option<String> {
        self.entries.lock().unwrap().get(key).cloned()
    }

    pub fn insert_raw(&self, key: &str, value: &str) {
        self.entries
            .lock()
            .unwrap()
            .insert(key.to_owned(), value.to_owned());
    }

    fn take_write(&self, key: &str) -> Result<(), KeychainError> {
        if self.unavailable.load(Ordering::SeqCst) {
            return Err(KeychainError::Unavailable);
        }
        if let Some(left) = self.key_write_budgets.lock().unwrap().get_mut(key) {
            if *left == 0 {
                return Err(KeychainError::Entry);
            }
            *left -= 1;
        }
        self.write_budget
            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |left| match left {
                usize::MAX => Some(usize::MAX),
                0 => None,
                n => Some(n - 1),
            })
            .map(|_| ())
            .map_err(|_| KeychainError::Unavailable)
    }
}

impl KeychainBackend for FakeKeychain {
    fn get(&self, key: &str) -> Result<Option<String>, KeychainError> {
        if self.unavailable.load(Ordering::SeqCst) {
            return Err(KeychainError::Unavailable);
        }
        Ok(self.get_raw(key))
    }

    fn set(&self, key: &str, value: &str) -> Result<(), KeychainError> {
        self.take_write(key)?;
        self.insert_raw(key, value);
        Ok(())
    }

    fn delete(&self, key: &str) -> Result<(), KeychainError> {
        self.take_write(key)?;
        self.entries.lock().unwrap().remove(key);
        Ok(())
    }
}

/// Opens an [`AppSecretStore`] on `fake`.
pub fn store_on(fake: &Arc<FakeKeychain>) -> AppSecretStore {
    AppSecretStore::open(fake.clone())
}

/// Starts an [`AppState`] in `data_dir` with a fresh, persistent fake keychain.
pub fn new_state(data_dir: &Path) -> Result<AppState, String> {
    AppState::with_secret_store(data_dir, store_on(&FakeKeychain::new()))
}
