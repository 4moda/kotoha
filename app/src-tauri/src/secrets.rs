//! Provider secret storage for the desktop app: an OS keychain backed [`SecretStore`] +
//! [`SecretWriter`] with an in-memory fallback, and the origin-bound view used to build
//! translators.
//!
//! - [`AppSecretStore::open_os_keychain`] persists every secret as one entry of the service
//!   [`KEYCHAIN_SERVICE`] (Windows Credential Manager, macOS Keychain, Linux Secret Service via
//!   the `keyring` crate). The entry name is the fixed [`SecretRef`] (e.g.
//!   `translation.deepl.api_key`).
//! - When the keychain cannot be used (for example Linux without a Secret Service provider), the
//!   store falls back to process memory and [`AppSecretStore::is_persistent`] is `false`, so the
//!   UI can say that secrets will not survive a restart.
//! - All known entries are read once at startup and kept in a write-through cache: reads never
//!   touch the keychain, writes go to the keychain first and only then to the cache.
//! - Errors and log lines are fixed strings: they never contain a secret value or keychain
//!   platform details (which could echo attributes).

use std::sync::Arc;

use kotoha_core::domain::{
    all_persisted_secret_refs, openai_key_origin_matches, url_origin, CoreError, Secret, SecretRef,
    SecretStore, SecretWriter, TranslationProviderConfig,
};
use kotoha_core::infrastructure::InMemorySecretStore;

/// Keychain service name under which every Kotoha secret is stored.
pub const KEYCHAIN_SERVICE: &str = "kotoha";

/// User-safe notice shown when secrets cannot be persisted.
pub const SECRETS_NOT_PERSISTED_NOTICE: &str = "The OS keychain is not available, so API keys \
     and the GAS URL are kept in memory only and will not be saved. You will have to re-enter \
     them after restarting Kotoha.";

/// User-safe notice shown when the stored OpenAI-compatible key is not used because the origin
/// of the current `base_url` cannot be determined (see [`openai_key_origin_mismatch_notice`]).
pub const OPENAI_KEY_UNRECOGNISED_BASE_URL_NOTICE: &str = "The stored OpenAI-compatible API key \
     is not used because the server of the current base URL cannot be determined. Check the base \
     URL before re-entering the API key.";

/// User-safe notice shown when the stored OpenAI-compatible key belongs to another origin.
///
/// The text is fixed except for the current target origin (`scheme://host[:port]` from
/// [`url_origin`], so it never carries a path, query or userinfo). Showing it lets the user
/// notice a `base_url` changed behind their back before re-entering the key. The key itself is
/// never part of the notice.
#[must_use]
pub fn openai_key_origin_mismatch_notice(base_url: &str) -> String {
    url_origin(base_url).map_or_else(
        || OPENAI_KEY_UNRECOGNISED_BASE_URL_NOTICE.to_owned(),
        |origin| {
            format!(
                "The stored OpenAI-compatible API key was saved for a different server, so it \
                 is not sent to the current server {origin}. Re-enter the API key only if you \
                 trust {origin}; if you did not change the base URL yourself, check it first."
            )
        },
    )
}

/// Failure classes of a [`KeychainBackend`]. Deliberately carries no platform message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeychainError {
    /// The keychain as a whole cannot be used (no store, locked, access denied, D-Bus missing).
    Unavailable,
    /// This one entry could not be read or written (bad encoding, too long, ambiguous, ...).
    Entry,
}

/// Minimal key/value view of a credential store, injectable so tests never touch the real OS
/// keychain.
pub trait KeychainBackend: Send + Sync {
    /// Returns the value stored under `key`, or `Ok(None)` when there is no entry.
    fn get(&self, key: &str) -> Result<Option<String>, KeychainError>;
    /// Stores `value` under `key`, replacing any previous value.
    fn set(&self, key: &str, value: &str) -> Result<(), KeychainError>;
    /// Deletes the entry under `key` (succeeds when there is none).
    fn delete(&self, key: &str) -> Result<(), KeychainError>;
}

/// [`KeychainBackend`] backed by the platform credential store through the `keyring` crate.
#[derive(Debug, Default, Clone, Copy)]
pub struct OsKeychain;

impl OsKeychain {
    fn entry(key: &str) -> Result<keyring::Entry, KeychainError> {
        keyring::Entry::new(KEYCHAIN_SERVICE, key).map_err(|err| classify(&err))
    }
}

const fn classify(err: &keyring::Error) -> KeychainError {
    use keyring::Error as E;
    match err {
        E::BadEncoding(_)
        | E::BadDataFormat(..)
        | E::TooLong(..)
        | E::Ambiguous(_)
        | E::NoEntry => KeychainError::Entry,
        // NoStorageAccess, PlatformFailure, NoDefaultStore, NotSupportedByStore, Invalid, and
        // anything added later: treat the whole store as unusable.
        _ => KeychainError::Unavailable,
    }
}

impl KeychainBackend for OsKeychain {
    fn get(&self, key: &str) -> Result<Option<String>, KeychainError> {
        match Self::entry(key)?.get_password() {
            Ok(value) => Ok(Some(value)),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(err) => Err(classify(&err)),
        }
    }

    fn set(&self, key: &str, value: &str) -> Result<(), KeychainError> {
        Self::entry(key)?
            .set_password(value)
            .map_err(|err| classify(&err))
    }

    fn delete(&self, key: &str) -> Result<(), KeychainError> {
        match Self::entry(key)?.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(err) => Err(classify(&err)),
        }
    }
}

/// The application's secret store: keychain-backed when available, otherwise memory only.
pub struct AppSecretStore {
    cache: InMemorySecretStore,
    backend: Option<Arc<dyn KeychainBackend>>,
}

impl std::fmt::Debug for AppSecretStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AppSecretStore")
            .field("cache", &self.cache)
            .field("persistent", &self.backend.is_some())
            .finish_non_exhaustive()
    }
}

impl AppSecretStore {
    /// A store that keeps secrets in memory only (tests, or no keychain).
    #[must_use]
    pub fn in_memory() -> Self {
        Self {
            cache: InMemorySecretStore::new(),
            backend: None,
        }
    }

    /// Opens the platform keychain ([`OsKeychain`]), falling back to memory when unavailable.
    #[must_use]
    pub fn open_os_keychain() -> Self {
        Self::open(Arc::new(OsKeychain))
    }

    /// Loads every known secret from `backend` into the cache. If the backend is unavailable,
    /// returns a memory-only store instead (see [`Self::is_persistent`]). A single unreadable
    /// entry is skipped (treated as not set) without disabling persistence.
    #[must_use]
    pub fn open(backend: Arc<dyn KeychainBackend>) -> Self {
        let cache = InMemorySecretStore::new();
        for secret_ref in all_persisted_secret_refs() {
            match backend.get(secret_ref.as_str()) {
                Ok(Some(value)) => {
                    if cache.set(&secret_ref, Secret::new(value)).is_err() {
                        eprintln!(
                            "warning: failed to cache a provider secret from the OS keychain"
                        );
                    }
                }
                Ok(None) => {}
                Err(KeychainError::Entry) => {
                    eprintln!(
                        "warning: a provider secret in the OS keychain could not be read and is ignored"
                    );
                }
                Err(KeychainError::Unavailable) => {
                    eprintln!(
                        "warning: the OS keychain is unavailable; provider secrets are kept in memory only and will not persist"
                    );
                    return Self::in_memory();
                }
            }
        }
        Self {
            cache,
            backend: Some(backend),
        }
    }

    /// `true` when secrets are written to the OS keychain and survive a restart.
    #[must_use]
    pub fn is_persistent(&self) -> bool {
        self.backend.is_some()
    }

    /// Notice for the UI when secrets cannot be persisted.
    #[must_use]
    pub fn persistence_notice(&self) -> Option<&'static str> {
        (!self.is_persistent()).then_some(SECRETS_NOT_PERSISTED_NOTICE)
    }
}

impl SecretStore for AppSecretStore {
    fn resolve(&self, secret_ref: &SecretRef) -> Result<Secret, CoreError> {
        self.cache.resolve(secret_ref)
    }
}

impl SecretWriter for AppSecretStore {
    fn set(&self, secret_ref: &SecretRef, value: Secret) -> Result<(), CoreError> {
        if let Some(backend) = &self.backend {
            backend
                .set(secret_ref.as_str(), value.expose())
                .map_err(|_| {
                    CoreError::SecretStore(
                        "failed to save the secret to the OS keychain".to_owned(),
                    )
                })?;
        }
        self.cache.set(secret_ref, value)
    }

    fn delete(&self, secret_ref: &SecretRef) -> Result<(), CoreError> {
        if let Some(backend) = &self.backend {
            backend.delete(secret_ref.as_str()).map_err(|_| {
                CoreError::SecretStore(
                    "failed to delete the secret from the OS keychain".to_owned(),
                )
            })?;
        }
        self.cache.delete(secret_ref)
    }

    fn persists_across_restarts(&self) -> bool {
        self.is_persistent()
    }
}

/// Read-only view of a [`SecretStore`] used to build translators for one provider config.
///
/// The OpenAI-compatible API key is only handed out when the origin recorded with it
/// (`translation.openai_compatible.api_key_origin`) equals the origin of the config's
/// `base_url`; otherwise it reads as missing. Every other secret passes through unchanged.
///
/// The decision is made for the `config` given to [`Self::new`], so a view must be built for
/// the very config a translator is created from (the app's factory builds one per
/// `TranslatorFactory::create` call) and never reused for another config.
#[derive(Debug)]
pub struct OriginBoundSecrets {
    inner: Arc<dyn SecretStore>,
    openai_key_allowed: bool,
}

impl OriginBoundSecrets {
    /// Creates the view of `inner` for `config`.
    #[must_use]
    pub fn new(inner: Arc<dyn SecretStore>, config: &TranslationProviderConfig) -> Self {
        let openai_key_allowed = openai_key_usable(inner.as_ref(), config);
        Self {
            inner,
            openai_key_allowed,
        }
    }
}

impl SecretStore for OriginBoundSecrets {
    fn resolve(&self, secret_ref: &SecretRef) -> Result<Secret, CoreError> {
        if *secret_ref == SecretRef::openai_api_key() && !self.openai_key_allowed {
            return Err(CoreError::SecretMissing(secret_ref.to_string()));
        }
        self.inner.resolve(secret_ref)
    }
}

/// `true` if the stored OpenAI-compatible key may be sent for `config` (always `false` for other
/// providers, so the key can never reach their hosts).
#[must_use]
pub fn openai_key_usable(store: &dyn SecretStore, config: &TranslationProviderConfig) -> bool {
    let TranslationProviderConfig::OpenAiCompatible { base_url, .. } = config else {
        return false;
    };
    let stored_origin = store
        .resolve_if_set(&SecretRef::openai_api_key_origin())
        .ok()
        .flatten();
    openai_key_origin_matches(stored_origin.as_ref(), base_url)
}

/// `true` if an OpenAI-compatible key is stored but must not be used for `config` because it was
/// entered for another origin.
#[must_use]
pub fn openai_key_origin_mismatch(
    store: &dyn SecretStore,
    config: &TranslationProviderConfig,
) -> bool {
    matches!(config, TranslationProviderConfig::OpenAiCompatible { .. })
        && store.is_configured(&SecretRef::openai_api_key())
        && !openai_key_usable(store, config)
}
