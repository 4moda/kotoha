//! Release helper: computes the `files` section of a model catalog manifest entry from a local,
//! already converted model directory (used by the `hash-model-files` binary).

use std::fs::{self, File};
use std::io::Read;
use std::path::Path;

use kotoha_core::domain::{validate_model_file_path, ModelFile, MAX_MODEL_FILE_PATH_DEPTH};
use serde::Serialize;
use sha2::{Digest, Sha256};

use crate::error::SetupError;
use crate::model_downloader::bytes_to_lower_hex;

/// Manifest fragment printed by `hash-model-files`: paste `files` and `size_mb` into the
/// matching entry of `crates/kotoha-core/assets/model-catalog.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ManifestEntry {
    /// Total size rounded up to whole MiB (for the entry's `size_mb`).
    pub size_mb: u64,
    /// Hashed files, sorted by path.
    pub files: Vec<ModelFile>,
}

/// Hashes every regular file below `model_dir` (hidden entries and `*.part` files are skipped)
/// and returns manifest entries whose URLs are `<base_url>/<path>`.
///
/// `base_url` must be an `https://` URL; the hosted layout must mirror the directory layout.
pub fn hash_model_dir(model_dir: &Path, base_url: &str) -> Result<ManifestEntry, SetupError> {
    let base = base_url.trim().trim_end_matches('/');
    if !base.starts_with("https://") || base.len() <= "https://".len() {
        return Err(SetupError::InvalidConfig(
            "base URL must be an https:// URL".to_owned(),
        ));
    }
    if !model_dir.is_dir() {
        return Err(SetupError::InvalidConfig(format!(
            "model directory '{}' does not exist",
            model_dir.display()
        )));
    }

    let mut relative_paths = Vec::new();
    collect_files(model_dir, "", 1, &mut relative_paths)?;
    relative_paths.sort();
    if relative_paths.is_empty() {
        return Err(SetupError::InvalidConfig(format!(
            "model directory '{}' contains no files",
            model_dir.display()
        )));
    }

    let mut files = Vec::with_capacity(relative_paths.len());
    let mut total: u64 = 0;
    for rel in relative_paths {
        validate_model_file_path(&rel).map_err(|err| SetupError::InvalidConfig(err.to_string()))?;
        let path = rel
            .split('/')
            .fold(model_dir.to_path_buf(), |p, c| p.join(c));
        let (size, sha256) = hash_file(&path)?;
        total = total.saturating_add(size);
        files.push(ModelFile {
            url: format!("{base}/{rel}"),
            path: rel,
            size_bytes: Some(size),
            sha256,
        });
    }
    let mib = 1024 * 1024;
    Ok(ManifestEntry {
        size_mb: total.div_ceil(mib).max(1),
        files,
    })
}

/// Renders a [`ManifestEntry`] as pretty JSON (2-space indent, trailing newline).
pub fn render_manifest_entry(entry: &ManifestEntry) -> Result<String, SetupError> {
    let mut json = serde_json::to_string_pretty(entry)
        .map_err(|err| SetupError::InvalidConfig(format!("failed to render manifest: {err}")))?;
    json.push('\n');
    Ok(json)
}

fn collect_files(
    dir: &Path,
    prefix: &str,
    depth: usize,
    out: &mut Vec<String>,
) -> Result<(), SetupError> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        let is_part = Path::new(&name)
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("part"));
        if name.starts_with('.') || is_part {
            continue;
        }
        let rel = if prefix.is_empty() {
            name
        } else {
            format!("{prefix}/{name}")
        };
        let file_type = entry.file_type()?;
        if file_type.is_dir() {
            if depth >= MAX_MODEL_FILE_PATH_DEPTH {
                return Err(SetupError::InvalidConfig(format!(
                    "'{rel}' is nested deeper than the manifest allows"
                )));
            }
            collect_files(&entry.path(), &rel, depth + 1, out)?;
        } else if file_type.is_file() {
            out.push(rel);
        } else {
            return Err(SetupError::InvalidConfig(format!(
                "'{rel}' is not a regular file (symlinks are not hashed)"
            )));
        }
    }
    Ok(())
}

fn hash_file(path: &Path) -> Result<(u64, String), SetupError> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 64 * 1024];
    let mut size: u64 = 0;
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        size = size.saturating_add(n as u64);
    }
    Ok((size, bytes_to_lower_hex(&hasher.finalize())))
}
