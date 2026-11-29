//! Streaming HTTPS model downloader with SSRF protection, progress reporting, and fail-closed SHA-256 verification.

use std::fmt::Write as _;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use kotoha_core::domain::{validate_model_file_path, ModelFile, ModelProfile};
use reqwest::{redirect, Client, Url};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::error::SetupError;

/// Default maximum HTTP redirects permitted while downloading model artifacts.
pub const DEFAULT_MAX_DOWNLOAD_REDIRECTS: usize = 5;

/// Default TCP/TLS connect timeout in seconds for model downloads.
pub const DEFAULT_DOWNLOAD_CONNECT_TIMEOUT_SECS: u64 = 30;

/// Default read-idle timeout in seconds: the download aborts only when no bytes arrive for this
/// long. Unlike a whole-request timeout, a slow but steady multi-GB download is never cut off.
pub const DEFAULT_DOWNLOAD_READ_TIMEOUT_SECS: u64 = 60;

/// Default hard upper bound for a single downloaded artifact (8 GiB).
pub const DEFAULT_MAX_DOWNLOAD_BYTES: u64 = 8 * 1024 * 1024 * 1024;

/// Allowed overshoot (percent) of the real size over the catalog `size_mb` estimate.
pub const DOWNLOAD_SIZE_MARGIN_PERCENT: u64 = 25;

/// Placeholder SHA-256 sentinel used in unreleased catalogs; rejected unless explicitly allowed.
pub use kotoha_core::domain::PENDING_RELEASE_MANIFEST_SHA256;

/// Phase of a model download operation emitted to progress callbacks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DownloadPhase {
    /// Validating URL, opening connection, and awaiting response headers.
    Connecting,
    /// Streaming response chunks into the `.part` temporary file.
    Downloading,
    /// Comparing computed SHA-256 digest and committing the atomic rename.
    Verifying,
    /// Download and verification finished successfully.
    Completed,
}

/// Progress snapshot emitted while downloading a model file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DownloadProgress {
    /// Logical model or artifact identifier associated with the download.
    pub model_id: String,
    /// Total bytes written to `.part` so far.
    pub bytes_downloaded: u64,
    /// Expected total byte size from HTTP `Content-Length`, if provided by the server.
    pub total_bytes: Option<u64>,
    /// Current lifecycle phase of the download.
    pub phase: DownloadPhase,
}

/// Configuration for [`ModelDownloader`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelDownloaderConfig {
    /// Connect timeout (applied via `reqwest::ClientBuilder::connect_timeout`).
    pub connect_timeout: Duration,
    /// Read-idle timeout between received chunks (applied via `reqwest::ClientBuilder::read_timeout`).
    pub read_timeout: Duration,
    /// Hard maximum number of bytes accepted for one download, regardless of the catalog size.
    pub max_download_bytes: u64,
    /// Maximum number of HTTP redirects to follow (must not exceed safe bounds; default `5`).
    pub max_redirects: usize,
    /// Explicit development override allowing [`PENDING_RELEASE_MANIFEST_SHA256`] without checksum
    /// verification. **MUST default to `false` (fail-closed)!**
    pub allow_unverified_in_dev: bool,
}

impl Default for ModelDownloaderConfig {
    fn default() -> Self {
        Self {
            connect_timeout: Duration::from_secs(DEFAULT_DOWNLOAD_CONNECT_TIMEOUT_SECS),
            read_timeout: Duration::from_secs(DEFAULT_DOWNLOAD_READ_TIMEOUT_SECS),
            max_download_bytes: DEFAULT_MAX_DOWNLOAD_BYTES,
            max_redirects: DEFAULT_MAX_DOWNLOAD_REDIRECTS,
            allow_unverified_in_dev: false,
        }
    }
}

/// Result metadata returned when [`ModelDownloader::download_file`] succeeds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DownloadedArtifact {
    /// Final destination path after atomic rename from `.part`.
    pub path: PathBuf,
    /// Total bytes written.
    pub bytes_downloaded: u64,
    /// Computed lowercase hex SHA-256 digest of the downloaded file.
    pub sha256: String,
    /// Whether SHA-256 was verified against an explicit 64-hex-digit digest.
    pub verified: bool,
}

/// Result metadata returned when [`ModelDownloader::download_model`] succeeds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DownloadedModel {
    /// Final model directory (`<models_root>/<model_id>`).
    pub dir: PathBuf,
    /// Per-file results, in manifest order (paths point into `dir`).
    pub files: Vec<DownloadedArtifact>,
    /// Total bytes written across all files.
    pub bytes_downloaded: u64,
    /// `true` only when every file was verified against a real SHA-256 digest.
    pub verified: bool,
}

/// Streaming model downloader enforcing HTTPS, SSRF protections, safe redirects, and SHA-256 checks.
#[derive(Debug, Clone)]
pub struct ModelDownloader {
    config: ModelDownloaderConfig,
}

impl Default for ModelDownloader {
    fn default() -> Self {
        Self::new()
    }
}

impl ModelDownloader {
    /// Creates a [`ModelDownloader`] with fail-closed security defaults (`allow_unverified_in_dev = false`).
    #[must_use]
    pub fn new() -> Self {
        Self {
            config: ModelDownloaderConfig::default(),
        }
    }

    /// Creates a [`ModelDownloader`] with explicit [`ModelDownloaderConfig`].
    #[must_use]
    pub const fn with_config(config: ModelDownloaderConfig) -> Self {
        Self { config }
    }

    /// Returns the downloader configuration.
    #[must_use]
    pub const fn config(&self) -> &ModelDownloaderConfig {
        &self.config
    }

    /// Validates `raw_url` against Kotoha's download security policy (HTTPS for non-loopback hosts,
    /// no embedded credentials, no private/unspecified/link-local/metadata IPs) and parses it into
    /// a [`Url`].
    pub fn validate_download_url(raw_url: &str) -> Result<Url, SetupError> {
        let trimmed = raw_url.trim();
        if trimmed.is_empty() {
            return Err(SetupError::InvalidConfig(
                "download URL must not be empty".to_owned(),
            ));
        }
        let parsed = Url::parse(trimmed)
            .map_err(|err| SetupError::InvalidConfig(format!("invalid download URL: {err}")))?;

        if !parsed.username().is_empty() || parsed.password().is_some() {
            return Err(SetupError::SecurityViolation(
                "download URL must not contain embedded userinfo (user:pass@)".to_owned(),
            ));
        }

        let Some(host) = parsed.host_str() else {
            return Err(SetupError::InvalidConfig(
                "download URL must include a host".to_owned(),
            ));
        };

        if is_link_local_or_metadata_host(host) {
            return Err(SetupError::SecurityViolation(format!(
                "refusing download from link-local/metadata host '{host}'"
            )));
        }

        if is_non_loopback_private_or_unspecified_host(host) {
            return Err(SetupError::SecurityViolation(format!(
                "refusing download from private or unspecified IP host '{host}'"
            )));
        }

        match parsed.scheme() {
            "https" => Ok(parsed),
            "http" => {
                if is_loopback_host(host) {
                    Ok(parsed)
                } else {
                    Err(SetupError::SecurityViolation(format!(
                        "plain http:// download is forbidden for non-loopback host '{host}'; https:// is required"
                    )))
                }
            }
            other => Err(SetupError::SecurityViolation(format!(
                "unsupported download URL scheme '{other}'; only https:// (or loopback http://) is allowed"
            ))),
        }
    }

    /// Downloads `url` to `dest_path`, verifying `expected_sha256` before atomically renaming
    /// `<dest>.part` into `dest_path`.
    ///
    /// Uses `dest_path`'s file name as `DownloadProgress::model_id` unless
    /// [`Self::download_file_for_model`] is used directly.
    pub async fn download_file<F>(
        &self,
        url: &str,
        dest_path: &Path,
        expected_sha256: &str,
        progress_cb: F,
    ) -> Result<DownloadedArtifact, SetupError>
    where
        F: FnMut(DownloadProgress),
    {
        let fallback_id = dest_path
            .file_name()
            .and_then(|n| n.to_str())
            .filter(|s| !s.is_empty())
            .unwrap_or("model")
            .to_owned();
        self.download_file_for_model(&fallback_id, url, dest_path, expected_sha256, progress_cb)
            .await
    }

    /// Downloads `url` for `model_id` into `dest_path`, streaming chunks to `<dest>.part`,
    /// reporting [`DownloadProgress`] updates, verifying SHA-256, and atomically renaming `.part`
    /// to `dest_path` (or deleting `.part` on any error or mismatch).
    pub async fn download_file_for_model<F>(
        &self,
        model_id: &str,
        url: &str,
        dest_path: &Path,
        expected_sha256: &str,
        progress_cb: F,
    ) -> Result<DownloadedArtifact, SetupError>
    where
        F: FnMut(DownloadProgress),
    {
        self.download_file_with_expected_size(
            model_id,
            url,
            dest_path,
            expected_sha256,
            None,
            progress_cb,
        )
        .await
    }

    /// Like [`Self::download_file_for_model`], additionally bounding the transfer by
    /// `expected_size_bytes` (the catalog estimate): `Content-Length` and the streamed byte count
    /// must not exceed it by more than [`DOWNLOAD_SIZE_MARGIN_PERCENT`], and never exceed
    /// [`ModelDownloaderConfig::max_download_bytes`].
    pub async fn download_file_with_expected_size<F>(
        &self,
        model_id: &str,
        url: &str,
        dest_path: &Path,
        expected_sha256: &str,
        expected_size_bytes: Option<u64>,
        mut progress_cb: F,
    ) -> Result<DownloadedArtifact, SetupError>
    where
        F: FnMut(DownloadProgress),
    {
        let size_limit = effective_size_limit(self.config.max_download_bytes, expected_size_bytes);
        let validated_url = Self::validate_download_url(url)?;
        let expected_digest =
            validate_expected_sha256(expected_sha256, self.config.allow_unverified_in_dev)?;

        if dest_path.as_os_str().is_empty() || dest_path.file_name().is_none() {
            return Err(SetupError::InvalidConfig(format!(
                "invalid model destination path '{}'",
                dest_path.display()
            )));
        }

        let initial_is_loopback = validated_url.host_str().is_some_and(is_loopback_host);
        let client = build_download_client(&self.config, initial_is_loopback)?;

        progress_cb(DownloadProgress {
            model_id: model_id.to_owned(),
            bytes_downloaded: 0,
            total_bytes: None,
            phase: DownloadPhase::Connecting,
        });

        let mut response = client
            .get(validated_url.clone())
            .send()
            .await
            .map_err(|err| map_download_reqwest_error(&err))?;

        let status = response.status();
        if !status.is_success() {
            let reason = status.canonical_reason().unwrap_or("HTTP Error");
            return Err(SetupError::Network(format!(
                "download failed for '{}' with HTTP {} {reason}",
                redact_url_for_error(response.url()),
                status.as_u16()
            )));
        }

        if let Some(declared) = response.content_length() {
            if declared > size_limit {
                return Err(SetupError::Network(format!(
                    "download size {declared} bytes exceeds the allowed maximum of {size_limit} bytes"
                )));
            }
        }

        if let Some(parent) = dest_path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)?;
            }
        }

        let part_path = unique_part_path_for(dest_path);
        let mut part_guard = PartFileCleanupGuard::new(part_path.clone());
        let (bytes_downloaded, actual_sha256, verified) = stream_and_verify_download(
            model_id,
            &mut response,
            dest_path,
            &part_path,
            expected_digest.as_deref(),
            size_limit,
            &mut progress_cb,
        )
        .await?;

        fs::rename(&part_path, dest_path)?;
        part_guard.disarm();

        progress_cb(DownloadProgress {
            model_id: model_id.to_owned(),
            bytes_downloaded,
            total_bytes: response.content_length(),
            phase: DownloadPhase::Completed,
        });

        Ok(DownloadedArtifact {
            path: dest_path.to_path_buf(),
            bytes_downloaded,
            sha256: actual_sha256,
            verified,
        })
    }

    /// Downloads every file of `profile` into `<models_root>/<model_id>/`.
    ///
    /// All entries are validated before any request is sent (safe relative paths, no duplicates,
    /// download URL policy, and a real SHA-256 digest unless
    /// [`ModelDownloaderConfig::allow_unverified_in_dev`] is set), so a catalog entry that still
    /// carries [`PENDING_RELEASE_MANIFEST_SHA256`] fails closed without touching the network.
    /// Files are streamed into a private staging directory and verified (SHA-256, plus the exact
    /// manifest size when known); the staging directory is renamed into place only after every
    /// file succeeded, so a model directory is either complete or left untouched. Progress is
    /// reported as one aggregate stream across all files.
    pub async fn download_model<F>(
        &self,
        profile: &ModelProfile,
        models_root: &Path,
        mut progress_cb: F,
    ) -> Result<DownloadedModel, SetupError>
    where
        F: FnMut(DownloadProgress),
    {
        let model_id = profile.model_id.as_str();
        if model_id.contains('/') || validate_model_file_path(model_id).is_err() {
            return Err(SetupError::InvalidConfig(format!(
                "model_id '{model_id}' is not a safe directory name"
            )));
        }
        let plan = self.plan_model_files(&profile.files)?;
        let total_bytes = profile
            .total_size_bytes()
            .unwrap_or_else(|| profile.estimated_size_bytes());

        let final_dir = models_root.join(model_id);
        let staging = sibling_work_dir(models_root, model_id, "staging");
        let mut staging_guard = DirCleanupGuard::new(staging.clone());
        fs::create_dir_all(&staging)?;

        let mut completed_bytes: u64 = 0;
        let mut artifacts = Vec::with_capacity(plan.len());
        for file in plan {
            let relative = relative_path(&file.path);
            let dest = staging.join(&relative);
            let offset = completed_bytes;
            let artifact = self
                .download_file_with_expected_size(
                    model_id,
                    &file.url,
                    &dest,
                    &file.sha256,
                    Some(file.size_bytes.unwrap_or(total_bytes)),
                    |p| {
                        progress_cb(DownloadProgress {
                            model_id: model_id.to_owned(),
                            bytes_downloaded: offset.saturating_add(p.bytes_downloaded),
                            total_bytes: Some(total_bytes),
                            phase: match p.phase {
                                DownloadPhase::Completed => DownloadPhase::Downloading,
                                other => other,
                            },
                        });
                    },
                )
                .await?;
            if let Some(expected_size) = file.size_bytes {
                if artifact.bytes_downloaded != expected_size {
                    return Err(SetupError::InvalidConfig(format!(
                        "model file '{}' is {} bytes but the manifest lists {expected_size}",
                        file.path, artifact.bytes_downloaded
                    )));
                }
            }
            completed_bytes = completed_bytes.saturating_add(artifact.bytes_downloaded);
            artifacts.push((relative, artifact));
        }

        commit_staging_dir(&staging, &final_dir, models_root, model_id)?;
        staging_guard.disarm();

        let verified = artifacts.iter().all(|(_, a)| a.verified);
        let files = artifacts
            .into_iter()
            .map(|(relative, artifact)| DownloadedArtifact {
                path: final_dir.join(relative),
                ..artifact
            })
            .collect();
        progress_cb(DownloadProgress {
            model_id: model_id.to_owned(),
            bytes_downloaded: completed_bytes,
            total_bytes: Some(total_bytes.max(completed_bytes)),
            phase: DownloadPhase::Completed,
        });
        Ok(DownloadedModel {
            dir: final_dir,
            files,
            bytes_downloaded: completed_bytes,
            verified,
        })
    }

    /// Validates every manifest entry up front (fail-closed: nothing is downloaded when any
    /// entry is invalid or carries an unverifiable digest).
    fn plan_model_files<'a>(
        &self,
        files: &'a [ModelFile],
    ) -> Result<Vec<&'a ModelFile>, SetupError> {
        if files.is_empty() {
            return Err(SetupError::InvalidConfig(
                "model manifest lists no files".to_owned(),
            ));
        }
        let mut seen = std::collections::HashSet::new();
        for file in files {
            validate_model_file_path(&file.path)
                .map_err(|err| SetupError::InvalidConfig(err.to_string()))?;
            if !seen.insert(file.path.as_str()) {
                return Err(SetupError::InvalidConfig(format!(
                    "model manifest lists '{}' more than once",
                    file.path
                )));
            }
            Self::validate_download_url(&file.url)?;
            validate_expected_sha256(&file.sha256, self.config.allow_unverified_in_dev)?;
        }
        Ok(files.iter().collect())
    }
}

async fn stream_and_verify_download<F>(
    model_id: &str,
    response: &mut reqwest::Response,
    dest_path: &Path,
    part_path: &Path,
    expected_digest: Option<&str>,
    size_limit: u64,
    progress_cb: &mut F,
) -> Result<(u64, String, bool), SetupError>
where
    F: FnMut(DownloadProgress),
{
    let mut part_file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(part_path)?;

    let total_bytes = response.content_length();
    let mut bytes_downloaded: u64 = 0;
    let mut hasher = Sha256::new();

    progress_cb(DownloadProgress {
        model_id: model_id.to_owned(),
        bytes_downloaded: 0,
        total_bytes,
        phase: DownloadPhase::Downloading,
    });

    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|err| map_download_reqwest_error(&err))?
    {
        let next_total = bytes_downloaded.saturating_add(chunk.len() as u64);
        if next_total > size_limit {
            return Err(SetupError::Network(format!(
                "download exceeded the allowed maximum of {size_limit} bytes; aborting"
            )));
        }
        part_file.write_all(&chunk)?;
        hasher.update(&chunk);
        bytes_downloaded = bytes_downloaded.saturating_add(chunk.len() as u64);
        progress_cb(DownloadProgress {
            model_id: model_id.to_owned(),
            bytes_downloaded,
            total_bytes,
            phase: DownloadPhase::Downloading,
        });
    }

    part_file.sync_all()?;
    drop(part_file);

    progress_cb(DownloadProgress {
        model_id: model_id.to_owned(),
        bytes_downloaded,
        total_bytes,
        phase: DownloadPhase::Verifying,
    });

    let actual_sha256 = bytes_to_lower_hex(&hasher.finalize());
    let verified = if let Some(expected) = expected_digest {
        if actual_sha256 != expected {
            return Err(SetupError::ChecksumMismatch {
                path: dest_path.to_path_buf(),
                expected: expected.to_owned(),
                actual: actual_sha256,
            });
        }
        true
    } else {
        false
    };

    Ok((bytes_downloaded, actual_sha256, verified))
}

/// Returns the byte limit for a download: the hard cap, tightened to the catalog estimate plus
/// [`DOWNLOAD_SIZE_MARGIN_PERCENT`] when one is known.
fn effective_size_limit(max_download_bytes: u64, expected_size_bytes: Option<u64>) -> u64 {
    expected_size_bytes.map_or(max_download_bytes, |expected| {
        let with_margin =
            expected.saturating_add(expected.saturating_mul(DOWNLOAD_SIZE_MARGIN_PERCENT) / 100);
        with_margin.min(max_download_bytes)
    })
}

/// Removes leftover `*.part` files and staging directories from interrupted downloads.
///
/// Looks at `models_root` itself and its immediate sub-directories (`<root>/<model_id>/`), and
/// removes the `<root>/.<model_id>.staging-*` / `.old-*` work directories left behind by an
/// interrupted [`ModelDownloader::download_model`]. Intended to run once at startup, before any
/// download is started. Returns the number of entries removed.
#[must_use]
pub fn cleanup_stale_part_files(models_root: &Path) -> usize {
    let mut removed = 0;
    let mut dirs = vec![models_root.to_path_buf()];
    if let Ok(entries) = fs::read_dir(models_root) {
        for entry in entries.flatten() {
            if !entry.file_type().is_ok_and(|t| t.is_dir()) {
                continue;
            }
            if is_download_work_dir(&entry.file_name().to_string_lossy()) {
                if fs::remove_dir_all(entry.path()).is_ok() {
                    removed += 1;
                }
            } else {
                dirs.push(entry.path());
            }
        }
    }
    for dir in dirs {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let is_part = path.extension().is_some_and(|ext| ext == "part");
            if is_part
                && entry.file_type().is_ok_and(|t| t.is_file())
                && fs::remove_file(&path).is_ok()
            {
                removed += 1;
            }
        }
    }
    removed
}

/// Computes the `<dest>.part` temporary path for `dest_path`.
#[must_use]
pub fn part_path_for(dest_path: &Path) -> PathBuf {
    let mut os_str = dest_path.as_os_str().to_os_string();
    os_str.push(".part");
    PathBuf::from(os_str)
}

fn unique_part_path_for(dest_path: &Path) -> PathBuf {
    static NEXT_PART_ID: AtomicU64 = AtomicU64::new(1);
    let seq = NEXT_PART_ID.fetch_add(1, Ordering::Relaxed);
    let mut os_str = dest_path.as_os_str().to_os_string();
    os_str.push(format!(".{}.{seq}.part", std::process::id()));
    PathBuf::from(os_str)
}

fn is_download_work_dir(name: &str) -> bool {
    name.starts_with('.') && (name.contains(".staging-") || name.contains(".old-"))
}

/// `<models_root>/.<model_id>.<kind>-<pid>-<seq>`: a sibling of the final model directory, so
/// the final rename stays on one filesystem.
fn sibling_work_dir(models_root: &Path, model_id: &str, kind: &str) -> PathBuf {
    static NEXT_DIR_ID: AtomicU64 = AtomicU64::new(1);
    let seq = NEXT_DIR_ID.fetch_add(1, Ordering::Relaxed);
    models_root.join(format!(".{model_id}.{kind}-{}-{seq}", std::process::id()))
}

fn relative_path(manifest_path: &str) -> PathBuf {
    manifest_path.split('/').collect()
}

/// Swaps `staging` into `final_dir`, keeping any previous installation until the swap succeeded.
fn commit_staging_dir(
    staging: &Path,
    final_dir: &Path,
    models_root: &Path,
    model_id: &str,
) -> Result<(), SetupError> {
    if !final_dir.exists() {
        fs::rename(staging, final_dir)?;
        return Ok(());
    }
    let backup = sibling_work_dir(models_root, model_id, "old");
    fs::rename(final_dir, &backup)?;
    if let Err(err) = fs::rename(staging, final_dir) {
        let _ = fs::rename(&backup, final_dir);
        return Err(err.into());
    }
    let _ = fs::remove_dir_all(&backup);
    Ok(())
}

struct DirCleanupGuard {
    path: PathBuf,
    armed: bool,
}

impl DirCleanupGuard {
    const fn new(path: PathBuf) -> Self {
        Self { path, armed: true }
    }

    const fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for DirCleanupGuard {
    fn drop(&mut self) {
        if self.armed {
            let _ = fs::remove_dir_all(&self.path);
        }
    }
}

fn validate_expected_sha256(
    expected_sha256: &str,
    allow_unverified_in_dev: bool,
) -> Result<Option<String>, SetupError> {
    let normalized = expected_sha256.trim().to_ascii_lowercase();
    if normalized == PENDING_RELEASE_MANIFEST_SHA256 {
        if allow_unverified_in_dev {
            return Ok(None);
        }
        return Err(SetupError::InvalidConfig(format!(
            "refusing unverified download with placeholder SHA-256 '{PENDING_RELEASE_MANIFEST_SHA256}' \
             (set allow_unverified_in_dev = true only for explicit development overrides)"
        )));
    }
    if normalized.len() != 64 || !normalized.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(SetupError::InvalidConfig(format!(
            "expected_sha256 must be a 64-character hex SHA-256 digest, got '{expected_sha256}'"
        )));
    }
    Ok(Some(normalized))
}

fn build_download_client(
    config: &ModelDownloaderConfig,
    allow_loopback_targets: bool,
) -> Result<Client, SetupError> {
    let max_hops = config.max_redirects.min(DEFAULT_MAX_DOWNLOAD_REDIRECTS);
    let policy = if max_hops == 0 {
        redirect::Policy::none()
    } else {
        let hops = Arc::new(AtomicUsize::new(0));
        redirect::Policy::custom(move |attempt| {
            let count = hops.fetch_add(1, Ordering::Relaxed) + 1;
            if count > max_hops || attempt.previous().len() > max_hops {
                return attempt.error("too many redirects");
            }

            let next_url = attempt.url();
            if !next_url.username().is_empty() || next_url.password().is_some() {
                return attempt.error("redirect URL contains embedded credentials");
            }

            let Some(host) = next_url.host_str() else {
                return attempt.error("redirect URL missing host");
            };

            if is_link_local_or_metadata_host(host) {
                return attempt.error("refusing redirect to link-local/metadata host");
            }
            if !allow_loopback_targets && is_private_or_loopback_host(host) {
                return attempt.error("refusing redirect to private/loopback host");
            }

            match next_url.scheme() {
                "https" => attempt.follow(),
                "http" => {
                    let downgraded_from_https = attempt
                        .previous()
                        .iter()
                        .any(|prev| prev.scheme().eq_ignore_ascii_case("https"));
                    if downgraded_from_https {
                        return attempt.error("refusing https:// to http:// redirect downgrade");
                    }
                    if allow_loopback_targets && is_loopback_host(host) {
                        attempt.follow()
                    } else {
                        attempt.error("refusing non-https redirect to non-loopback host")
                    }
                }
                _ => attempt.error("refusing redirect to non-http(s) scheme"),
            }
        })
    };

    Client::builder()
        .connect_timeout(config.connect_timeout)
        .read_timeout(config.read_timeout)
        .redirect(policy)
        .use_rustls_tls()
        .build()
        .map_err(|err| SetupError::Network(format!("failed to initialize HTTP downloader: {err}")))
}

fn map_download_reqwest_error(err: &reqwest::Error) -> SetupError {
    let detail = err.url().map_or_else(
        || err.to_string(),
        |url| {
            err.to_string()
                .replace(url.as_str(), &redact_url_for_error(url))
        },
    );
    if err.is_redirect() && detail.contains("refusing") {
        return SetupError::SecurityViolation(format!("download redirect blocked: {detail}"));
    }
    if err.is_timeout() {
        SetupError::Network(format!("download timed out: {detail}"))
    } else if err.is_connect() {
        SetupError::Network(format!("download connection failed: {detail}"))
    } else if err.is_redirect() {
        SetupError::Network(format!("download redirect failed: {detail}"))
    } else {
        SetupError::Network(format!("download failed: {detail}"))
    }
}

fn redact_url_for_error(url: &Url) -> String {
    let host = url.host_str().unwrap_or("<unknown>");
    url.port().map_or_else(
        || format!("{}://{host}/...", url.scheme()),
        |port| format!("{}://{host}:{port}/...", url.scheme()),
    )
}

fn parse_ip_host(host: &str) -> Option<IpAddr> {
    let stripped = host.trim_start_matches('[').trim_end_matches(']');
    let without_zone = stripped.split('%').next().unwrap_or(stripped);
    without_zone.parse::<IpAddr>().ok()
}

fn is_loopback_host(host: &str) -> bool {
    if host.eq_ignore_ascii_case("localhost") || host.ends_with(".localhost") {
        return true;
    }
    match parse_ip_host(host) {
        Some(IpAddr::V4(v4)) => v4.is_loopback(),
        Some(IpAddr::V6(v6)) => v6.is_loopback(),
        None => false,
    }
}

fn is_link_local_or_metadata_host(host: &str) -> bool {
    if host.eq_ignore_ascii_case("metadata.google.internal") {
        return true;
    }
    match parse_ip_host(host) {
        Some(IpAddr::V4(v4)) => v4.is_link_local(),
        Some(IpAddr::V6(v6)) => {
            let first16 = v6.segments()[0];
            (first16 & 0xffc0) == 0xfe80 || v6.to_ipv4_mapped().is_some_and(|v4| v4.is_link_local())
        }
        None => false,
    }
}

fn is_non_loopback_private_or_unspecified_host(host: &str) -> bool {
    if is_loopback_host(host) {
        return false;
    }
    match parse_ip_host(host) {
        Some(IpAddr::V4(v4)) => v4.is_private() || v4.is_unspecified(),
        Some(IpAddr::V6(v6)) => {
            let seg0 = v6.segments()[0];
            let is_ula = (seg0 & 0xfe00) == 0xfc00;
            v6.is_unspecified()
                || is_ula
                || v6
                    .to_ipv4_mapped()
                    .is_some_and(|v4| !v4.is_loopback() && (v4.is_private() || v4.is_unspecified()))
        }
        None => false,
    }
}

fn is_private_or_loopback_host(host: &str) -> bool {
    is_loopback_host(host)
        || is_link_local_or_metadata_host(host)
        || is_non_loopback_private_or_unspecified_host(host)
        || matches!(parse_ip_host(host), Some(IpAddr::V4(v4)) if v4.is_documentation())
}

pub(crate) fn bytes_to_lower_hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        let _ = write!(out, "{b:02x}");
    }
    out
}

struct PartFileCleanupGuard {
    path: PathBuf,
    armed: bool,
}

impl PartFileCleanupGuard {
    const fn new(path: PathBuf) -> Self {
        Self { path, armed: true }
    }

    const fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for PartFileCleanupGuard {
    fn drop(&mut self) {
        if self.armed {
            let _ = fs::remove_file(&self.path);
        }
    }
}
