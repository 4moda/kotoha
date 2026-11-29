//! Model catalog manifest: [`ModelProfile`] / [`ModelFile`] entities, validation rules, and the
//! built-in catalog embedded from `crates/kotoha-core/assets/model-catalog.json`.
//!
//! The JSON manifest is the single source of truth for the catalog. Rust embeds it with
//! [`include_str!`] and the UI imports the same file for its browser-only demo mode; inside Tauri
//! the UI receives the parsed catalog through the app snapshot.

use std::collections::HashSet;
use std::sync::OnceLock;

use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::domain::entities::{ComputeDevice, ModelBackend};
use crate::domain::error::CoreError;

/// Raw JSON of the built-in model catalog manifest.
pub const BUILTIN_MODEL_CATALOG_JSON: &str = include_str!("../../assets/model-catalog.json");

/// Manifest schema version understood by this build.
pub const MODEL_CATALOG_SCHEMA_VERSION: u32 = 1;

/// Placeholder digest for model files whose release artifacts are not hosted yet.
///
/// Downloaders and loaders must refuse files carrying this value unless an explicit development
/// override is set (fail-closed).
pub const PENDING_RELEASE_MANIFEST_SHA256: &str = "pending-release-manifest";

/// Maximum number of `/`-separated components in a [`ModelFile::path`].
pub const MAX_MODEL_FILE_PATH_DEPTH: usize = 4;

/// Maximum byte length of a [`ModelFile::path`].
pub const MAX_MODEL_FILE_PATH_LEN: usize = 255;

/// Commercial-use caution derived from a model's license.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum LicenseCaution {
    /// The license permits commercial use (attribution / share-alike terms may still apply).
    CommercialOk,
    /// The license forbids commercial use (e.g. `CC-BY-NC-4.0`).
    NonCommercial,
}

/// One file of a model artifact (`CTranslate2` models consist of `model.bin` plus config and
/// tokenizer/vocabulary files).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(deny_unknown_fields)]
pub struct ModelFile {
    /// Path relative to the model directory, `/`-separated (e.g. `"model.bin"`).
    pub path: String,
    /// HTTPS download URL of this file.
    pub url: String,
    /// Exact size in bytes. May be `null` only while `sha256` is still
    /// [`PENDING_RELEASE_MANIFEST_SHA256`].
    pub size_bytes: Option<u64>,
    /// Lowercase hex SHA-256 digest, or [`PENDING_RELEASE_MANIFEST_SHA256`] until the release
    /// artifact is hosted.
    pub sha256: String,
}

impl ModelFile {
    /// Returns `true` while this file still carries the [`PENDING_RELEASE_MANIFEST_SHA256`]
    /// placeholder instead of a real digest.
    #[must_use]
    pub fn is_pending(&self) -> bool {
        self.sha256.trim() == PENDING_RELEASE_MANIFEST_SHA256
    }

    /// Validates this entry: safe relative path, `https://` URL, and either a real digest with a
    /// known size or the pending placeholder.
    pub fn validate(&self) -> Result<(), CoreError> {
        validate_model_file_path(&self.path)?;
        if !self.url.starts_with("https://") || self.url.trim() != self.url {
            return Err(invalid(format!(
                "model file '{}' must use an https:// URL",
                self.path
            )));
        }
        if self.is_pending() {
            return Ok(());
        }
        if !is_lower_hex_sha256(&self.sha256) {
            return Err(invalid(format!(
                "model file '{}' has a malformed sha256 (expected 64 lowercase hex digits or '{PENDING_RELEASE_MANIFEST_SHA256}')",
                self.path
            )));
        }
        match self.size_bytes {
            Some(size) if size > 0 => Ok(()),
            _ => Err(invalid(format!(
                "model file '{}' has a sha256 but no positive size_bytes",
                self.path
            ))),
        }
    }
}

/// Downloadable/selectable model profile metadata for runtime engine selection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(deny_unknown_fields)]
pub struct ModelProfile {
    /// Unique catalog ID (e.g., `"fugumt-en-ja-int8"`); also the model directory name.
    pub model_id: String,
    /// Human-friendly display label.
    pub display_name: String,
    /// Execution backend.
    pub backend: ModelBackend,
    /// Supported translation pairs (e.g. `"en->ja"`) or `"multilingual"`.
    pub supported_langs: Vec<String>,
    /// Recommended compute device (must be one of `supported_devices`).
    pub recommended_device: ComputeDevice,
    /// Compute devices this artifact can run on.
    pub supported_devices: Vec<ComputeDevice>,
    /// Quantization / compute type the artifact was converted with (e.g. `"int8"`, `"float16"`).
    pub compute_type: String,
    /// Approximate download/disk footprint in megabytes (display, and the download size bound
    /// while exact file sizes are pending).
    pub size_mb: u32,
    /// SPDX or model license identifier (e.g., `"CC-BY-SA-4.0"`, `"CC-BY-NC-4.0"`).
    pub license: String,
    /// Whether the license permits commercial use.
    pub license_caution: LicenseCaution,
    /// One-line description shown in the model picker.
    pub summary: String,
    /// Files making up the model directory, each with its own URL, size and SHA-256.
    pub files: Vec<ModelFile>,
}

impl ModelProfile {
    /// Returns `true` when any file still carries the pending SHA-256 placeholder.
    #[must_use]
    pub fn has_pending_hashes(&self) -> bool {
        self.files.iter().any(ModelFile::is_pending)
    }

    /// Sum of the exact file sizes, or `None` when any size is unknown.
    #[must_use]
    pub fn total_size_bytes(&self) -> Option<u64> {
        self.files
            .iter()
            .try_fold(0u64, |acc, f| f.size_bytes.map(|s| acc.saturating_add(s)))
    }

    /// Approximate footprint (`size_mb`) in bytes.
    #[must_use]
    pub fn estimated_size_bytes(&self) -> u64 {
        u64::from(self.size_mb).saturating_mul(1024 * 1024)
    }

    /// Validates the profile's own fields and every [`ModelFile`].
    pub fn validate(&self) -> Result<(), CoreError> {
        let id = &self.model_id;
        if !is_safe_component(id) {
            return Err(invalid(format!(
                "model_id '{id}' is not a safe directory name"
            )));
        }
        let required_text = [
            ("display_name", &self.display_name),
            ("compute_type", &self.compute_type),
            ("license", &self.license),
            ("summary", &self.summary),
        ];
        for (field, value) in required_text {
            if value.trim().is_empty() {
                return Err(invalid(format!("model '{id}' has an empty {field}")));
            }
        }
        if self.supported_langs.is_empty()
            || self.supported_langs.iter().any(|l| l.trim().is_empty())
        {
            return Err(invalid(format!("model '{id}' must list supported_langs")));
        }
        if self.supported_devices.is_empty()
            || !self.supported_devices.contains(&self.recommended_device)
        {
            return Err(invalid(format!(
                "model '{id}' must list its recommended_device in supported_devices"
            )));
        }
        if self.size_mb == 0 {
            return Err(invalid(format!(
                "model '{id}' must have a positive size_mb"
            )));
        }
        if self.files.is_empty() {
            return Err(invalid(format!("model '{id}' must list at least one file")));
        }
        let mut seen = HashSet::new();
        for file in &self.files {
            file.validate()?;
            if !seen.insert(file.path.as_str()) {
                return Err(invalid(format!(
                    "model '{id}' lists file '{}' more than once",
                    file.path
                )));
            }
        }
        if self.backend == ModelBackend::CTranslate2 && !seen.contains("model.bin") {
            return Err(invalid(format!(
                "CTranslate2 model '{id}' must include model.bin"
            )));
        }
        Ok(())
    }
}

/// Versioned model catalog manifest (`model-catalog.json`).
///
/// A future release may ship this file signed (detached signature verified against a pinned
/// public key before parsing); see `DESIGN.md`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(deny_unknown_fields)]
pub struct ModelCatalogManifest {
    /// Manifest schema version (must equal [`MODEL_CATALOG_SCHEMA_VERSION`]).
    pub schema_version: u32,
    /// Catalog entries in display order.
    pub models: Vec<ModelProfile>,
}

impl ModelCatalogManifest {
    /// Parses and validates a manifest from JSON.
    pub fn from_json(json: &str) -> Result<Self, CoreError> {
        let manifest: Self = serde_json::from_str(json)
            .map_err(|err| invalid(format!("model catalog is not valid JSON: {err}")))?;
        manifest.validate()?;
        Ok(manifest)
    }

    /// Validates schema version, unique model IDs, and every profile.
    pub fn validate(&self) -> Result<(), CoreError> {
        if self.schema_version != MODEL_CATALOG_SCHEMA_VERSION {
            return Err(invalid(format!(
                "unsupported model catalog schema_version {} (expected {MODEL_CATALOG_SCHEMA_VERSION})",
                self.schema_version
            )));
        }
        if self.models.is_empty() {
            return Err(invalid("model catalog must not be empty".to_owned()));
        }
        let mut ids = HashSet::new();
        for model in &self.models {
            model.validate()?;
            if !ids.insert(model.model_id.as_str()) {
                return Err(invalid(format!(
                    "model catalog lists model_id '{}' more than once",
                    model.model_id
                )));
            }
        }
        Ok(())
    }
}

/// Returns the parsed built-in manifest (parsed once, then cached).
pub fn builtin_model_catalog() -> Result<&'static ModelCatalogManifest, CoreError> {
    static BUILTIN: OnceLock<Result<ModelCatalogManifest, String>> = OnceLock::new();
    BUILTIN
        .get_or_init(|| {
            ModelCatalogManifest::from_json(BUILTIN_MODEL_CATALOG_JSON).map_err(|e| e.to_string())
        })
        .as_ref()
        .map_err(|msg| CoreError::InvalidModelCatalog(msg.clone()))
}

/// Returns the built-in catalog of translation [`ModelProfile`]s.
///
/// Returns an empty list (and logs) if the embedded manifest is invalid; a test guarantees that
/// the shipped manifest parses.
#[must_use]
pub fn default_model_catalog() -> Vec<ModelProfile> {
    builtin_model_catalog().map_or_else(
        |_| {
            tracing::error!("built-in model catalog manifest is invalid");
            Vec::new()
        },
        |manifest| manifest.models.clone(),
    )
}

/// Validates a manifest file path: relative, `/`-separated, at most
/// [`MAX_MODEL_FILE_PATH_DEPTH`] components of `[A-Za-z0-9._-]`, no `.`/`..` components.
pub fn validate_model_file_path(path: &str) -> Result<(), CoreError> {
    if path.is_empty() || path.len() > MAX_MODEL_FILE_PATH_LEN {
        return Err(invalid(format!(
            "model file path '{path}' has an invalid length"
        )));
    }
    let components: Vec<&str> = path.split('/').collect();
    if components.len() > MAX_MODEL_FILE_PATH_DEPTH
        || !components.iter().all(|c| is_safe_component(c))
    {
        return Err(invalid(format!(
            "model file path '{path}' must be a relative path of safe components"
        )));
    }
    Ok(())
}

fn is_safe_component(component: &str) -> bool {
    !component.is_empty()
        && component != "."
        && component != ".."
        && !component.starts_with('.')
        && component
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

fn is_lower_hex_sha256(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

const fn invalid(message: String) -> CoreError {
    CoreError::InvalidModelCatalog(message)
}
