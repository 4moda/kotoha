//! TypeScript binding generation for types that cross the Tauri boundary.
//!
//! Rust is the single source of truth: the UI's `app/ui/src/types/generated/*.ts` files are
//! rendered from these types with [`ts_rs`] and checked in. Tests in `kotoha-core` and
//! `kotoha-app` re-render them and fail when the checked-in files are stale; run them with
//! `KOTOHA_UPDATE_TS_BINDINGS=1` to rewrite the files instead.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use ts_rs::{Config, ExportError, TS};

use crate::domain::{
    ModelCatalogManifest, ProviderSecretKind, SubtitleEntry, TranslationProviderConfig,
};

/// Generated bindings directory, relative to the repository root.
pub const GENERATED_TS_DIR: &str = "app/ui/src/types/generated";

/// Environment variable that switches the binding check into rewrite mode.
pub const UPDATE_TS_BINDINGS_ENV: &str = "KOTOHA_UPDATE_TS_BINDINGS";

/// Rendered bindings: file name (e.g. `"SubtitleEntry.ts"`) to file contents.
pub type RenderedBindings = BTreeMap<String, String>;

/// Exports one root type (with its dependencies) using a ts-rs [`Config`].
type Exporter = fn(&Config) -> Result<(), ExportError>;

/// Collects the exporters of a set of root types (each exported with its dependencies).
#[derive(Default)]
pub struct BindingSet {
    exporters: Vec<Exporter>,
}

impl BindingSet {
    /// Creates an empty set.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds root type `T` (its dependencies are exported too).
    #[must_use]
    pub fn with<T: TS + 'static>(mut self) -> Self {
        self.exporters.push(T::export_all);
        self
    }

    /// Adds every root type of another set.
    #[must_use]
    pub fn extend(mut self, other: Self) -> Self {
        self.exporters.extend(other.exporters);
        self
    }

    /// Renders all bindings into memory (via a private temporary directory).
    pub fn render(&self) -> Result<RenderedBindings, String> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let tmp = std::env::temp_dir().join(format!(
            "kotoha-ts-bindings-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let result = self.render_into(&tmp);
        let _ = fs::remove_dir_all(&tmp);
        result
    }

    fn render_into(&self, dir: &Path) -> Result<RenderedBindings, String> {
        fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        let cfg = ts_config(dir);
        for export in &self.exporters {
            export(&cfg).map_err(|e| e.to_string())?;
        }
        read_ts_files(dir)
    }
}

/// ts-rs configuration used for all Kotoha bindings: 64-bit integers are emitted as `number`
/// because `serde_json` serializes them as JSON numbers.
#[must_use]
pub fn ts_config(out_dir: &Path) -> Config {
    Config::new()
        .with_large_int("number")
        .with_out_dir(out_dir.to_path_buf())
}

/// Root types owned by `kotoha-core` that the UI consumes.
#[must_use]
pub fn core_bindings() -> BindingSet {
    BindingSet::new()
        .with::<SubtitleEntry>()
        .with::<TranslationProviderConfig>()
        .with::<ProviderSecretKind>()
        .with::<ModelCatalogManifest>()
}

/// Reads every `*.ts` file in `dir` (non-recursive), normalizing line endings and trailing
/// whitespace.
pub fn read_ts_files(dir: &Path) -> Result<RenderedBindings, String> {
    let mut out = BTreeMap::new();
    let entries = fs::read_dir(dir).map_err(|e| e.to_string())?;
    for entry in entries {
        let path = entry.map_err(|e| e.to_string())?.path();
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if !path.is_file() || path.extension().and_then(|e| e.to_str()) != Some("ts") {
            continue;
        }
        let text = fs::read_to_string(&path).map_err(|e| e.to_string())?;
        out.insert(name.to_owned(), normalize(&text));
    }
    Ok(out)
}

/// Normalizes line endings to LF and strips trailing whitespace (ts-rs emits `{ ` line ends),
/// so checked-in files satisfy `.editorconfig` and compare equal on CRLF checkouts.
fn normalize(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for line in text.lines() {
        out.push_str(line.trim_end());
        out.push('\n');
    }
    out
}

/// Outcome of comparing rendered bindings with the checked-in directory.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct BindingsDiff {
    /// Files whose contents differ or which are missing on disk.
    pub stale: Vec<String>,
    /// Files on disk that no rendered type produces (only reported in exact mode).
    pub extra: Vec<String>,
}

impl BindingsDiff {
    /// `true` when the checked-in files match.
    #[must_use]
    pub const fn is_clean(&self) -> bool {
        self.stale.is_empty() && self.extra.is_empty()
    }
}

/// Compares `rendered` with the `*.ts` files in `dir`. With `exact`, files on disk that are not
/// rendered count as stale too (use it from the crate that renders the complete set).
pub fn diff_bindings(
    rendered: &RenderedBindings,
    dir: &Path,
    exact: bool,
) -> Result<BindingsDiff, String> {
    let on_disk = if dir.is_dir() {
        read_ts_files(dir)?
    } else {
        BTreeMap::new()
    };
    let stale = rendered
        .iter()
        .filter(|(name, text)| on_disk.get(*name) != Some(*text))
        .map(|(name, _)| name.clone())
        .collect();
    let extra = if exact {
        on_disk
            .keys()
            .filter(|name| !rendered.contains_key(*name))
            .cloned()
            .collect()
    } else {
        Vec::new()
    };
    Ok(BindingsDiff { stale, extra })
}

/// Writes `rendered` into `dir`; with `exact`, removes other `*.ts` files first.
pub fn write_bindings(rendered: &RenderedBindings, dir: &Path, exact: bool) -> Result<(), String> {
    fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    if exact {
        for name in read_ts_files(dir)?.keys() {
            if !rendered.contains_key(name) {
                fs::remove_file(dir.join(name)).map_err(|e| e.to_string())?;
            }
        }
    }
    for (name, text) in rendered {
        fs::write(dir.join(name), text).map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// Checks (or, when [`UPDATE_TS_BINDINGS_ENV`] is set, rewrites) the checked-in bindings in
/// the [`GENERATED_TS_DIR`] directory below `repo_root`. Returns the diff found before any
/// rewrite.
pub fn check_or_update_bindings(
    set: &BindingSet,
    repo_root: &Path,
    exact: bool,
) -> Result<BindingsDiff, String> {
    let dir: PathBuf = repo_root.join(GENERATED_TS_DIR);
    let rendered = set.render()?;
    let diff = diff_bindings(&rendered, &dir, exact)?;
    let update = std::env::var(UPDATE_TS_BINDINGS_ENV).is_ok_and(|v| !v.is_empty() && v != "0");
    if update && !diff.is_clean() {
        write_bindings(&rendered, &dir, exact)?;
        return Ok(BindingsDiff::default());
    }
    Ok(diff)
}
