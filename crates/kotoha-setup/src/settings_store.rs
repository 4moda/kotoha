//! Application settings store with atomic JSON persistence.
//!
//! Settings contain no secrets at all (see `kotoha_core::domain::SecretStore`), so they are
//! serialized as-is. Settings files written by older builds that embedded plaintext keys are
//! migrated on load: the values move into the secret store and the file is rewritten (unless
//! the store does not persist or a value is over its cap; the plaintext is then left in place).

use std::fs::{self, File};
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use kotoha_core::domain::{
    url_origin, ComputeDevice, GlossarySettings, LanguageCode, ProviderSecretKind, Secret,
    SecretRef, SecretWriter, TranslationProviderConfig, DEFAULT_HOTWORDS_SCORE,
};
use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::error::SetupError;

/// Default overlay background opacity (`0.82`).
pub const DEFAULT_OVERLAY_OPACITY: f32 = 0.82;

/// Default overlay subtitle font size in pixels (`20`).
pub const DEFAULT_OVERLAY_FONT_SIZE_PX: u16 = 20;

/// Default maximum rendered subtitle text lines in the overlay (`4`).
pub const DEFAULT_OVERLAY_MAX_LINES: u8 = 4;

/// Default subtitle auto-fade delay in seconds (`8`).
pub const DEFAULT_OVERLAY_FADE_OUT_SECONDS: u16 = 8;

/// Default subtitle font weight (`600`).
pub const DEFAULT_OVERLAY_FONT_WEIGHT: u16 = 600;

/// Default subtitle line height as a multiple of the font size (`1.4`).
pub const DEFAULT_OVERLAY_LINE_HEIGHT: f32 = 1.4;

/// Default subtitle text outline width in pixels (`2`).
pub const DEFAULT_OVERLAY_OUTLINE_PX: u8 = 2;

/// Allowed subtitle font weights (CSS numeric weights, multiples of 100).
pub const OVERLAY_FONT_WEIGHT_RANGE: std::ops::RangeInclusive<u16> = 100..=900;

/// Allowed subtitle line heights (multiple of the font size).
pub const OVERLAY_LINE_HEIGHT_RANGE: std::ops::RangeInclusive<f32> = 1.0..=2.5;

/// Allowed subtitle outline widths in pixels (`0` = no outline, drop shadow only).
pub const OVERLAY_OUTLINE_PX_RANGE: std::ops::RangeInclusive<u8> = 0..=6;

/// Allowed auto-fade delays in seconds (`0` = never fade).
pub const OVERLAY_FADE_OUT_SECONDS_RANGE: std::ops::RangeInclusive<u16> = 0..=300;

/// Default overlay X position (`80`).
pub const DEFAULT_OVERLAY_POSITION_X: i32 = 80;

/// Default overlay Y position (`680`).
pub const DEFAULT_OVERLAY_POSITION_Y: i32 = 680;

/// Default overlay width in logical pixels (`760`).
pub const DEFAULT_OVERLAY_WIDTH: u32 = 760;

/// Default overlay height in logical pixels (`260`).
pub const DEFAULT_OVERLAY_HEIGHT: u32 = 260;

/// Default settings JSON filename.
pub const SETTINGS_FILENAME: &str = "kotoha-settings.json";

/// Placeholder older builds wrote instead of a real secret; never migrated as a value.
const LEGACY_SECRET_SENTINEL: &str = "__KOTOHA_SECRET_STORE__";

/// Subtitle font family preset. The UI maps each preset to a CSS font stack, so no
/// user-supplied CSS ever reaches the overlay.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum OverlayFontFamily {
    /// System UI sans-serif (Japanese gothic) stack.
    #[default]
    SansSerif,
    /// Serif (Japanese mincho) stack.
    Serif,
    /// Rounded sans-serif stack (falls back to sans-serif).
    Rounded,
    /// Monospace stack.
    Monospace,
}

const fn default_show_speaker_name() -> bool {
    true
}

const fn default_font_weight() -> u16 {
    DEFAULT_OVERLAY_FONT_WEIGHT
}

const fn default_line_height() -> f32 {
    DEFAULT_OVERLAY_LINE_HEIGHT
}

const fn default_outline_px() -> u8 {
    DEFAULT_OVERLAY_OUTLINE_PX
}

/// Persistent styling and geometry preferences for the transparent subtitle overlay window.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OverlayStyleSettings {
    /// Background opacity in `0.0..=1.0` (`0.0` = fully transparent; the text outline keeps
    /// subtitles readable).
    pub opacity: f32,
    /// Subtitle font size in pixels (`10..=72`).
    pub font_size_px: u16,
    /// Maximum rendered subtitle text lines (`1..=20`); the overlay height is fixed to this many
    /// lines.
    pub max_lines: u8,
    /// Whether to display original source speech alongside translated text.
    pub show_source_text: bool,
    /// Seconds without new speech before subtitles fade out (`0..=300`, `0` = never fade).
    pub fade_out_seconds: u16,
    /// Whether to prefix each utterance with the speaker name.
    #[serde(default = "default_show_speaker_name")]
    pub show_speaker_name: bool,
    /// Subtitle font family preset.
    #[serde(default)]
    pub font_family: OverlayFontFamily,
    /// Subtitle font weight (`100..=900`, multiples of 100).
    #[serde(default = "default_font_weight")]
    pub font_weight: u16,
    /// Line height as a multiple of the font size (`1.0..=2.5`).
    #[serde(default = "default_line_height")]
    pub line_height: f32,
    /// Text outline width in pixels (`0..=6`, `0` = drop shadow only).
    #[serde(default = "default_outline_px")]
    pub outline_px: u8,
    /// When `true`, overlay is click-through and locked in position.
    pub locked: bool,
    /// Screen X coordinate in logical pixels.
    pub position_x: i32,
    /// Screen Y coordinate in logical pixels.
    pub position_y: i32,
    /// Overlay window width in logical pixels.
    pub width: u32,
    /// Overlay window height in logical pixels.
    pub height: u32,
}

impl Default for OverlayStyleSettings {
    fn default() -> Self {
        Self {
            opacity: DEFAULT_OVERLAY_OPACITY,
            font_size_px: DEFAULT_OVERLAY_FONT_SIZE_PX,
            max_lines: DEFAULT_OVERLAY_MAX_LINES,
            show_source_text: true,
            fade_out_seconds: DEFAULT_OVERLAY_FADE_OUT_SECONDS,
            show_speaker_name: true,
            font_family: OverlayFontFamily::SansSerif,
            font_weight: DEFAULT_OVERLAY_FONT_WEIGHT,
            line_height: DEFAULT_OVERLAY_LINE_HEIGHT,
            outline_px: DEFAULT_OVERLAY_OUTLINE_PX,
            locked: true,
            position_x: DEFAULT_OVERLAY_POSITION_X,
            position_y: DEFAULT_OVERLAY_POSITION_Y,
            width: DEFAULT_OVERLAY_WIDTH,
            height: DEFAULT_OVERLAY_HEIGHT,
        }
    }
}

impl OverlayStyleSettings {
    /// Validates geometry, opacity, typography, line count and fade bounds.
    pub fn validate(&self) -> Result<(), SetupError> {
        let invalid = |message: &str| Err(SetupError::InvalidConfig(message.to_owned()));
        if !self.opacity.is_finite() || !(0.0..=1.0).contains(&self.opacity) {
            return invalid("overlay.opacity must be finite and within 0.0..=1.0");
        }
        if !(10..=72).contains(&self.font_size_px) {
            return Err(SetupError::InvalidConfig(format!(
                "overlay.font_size_px must be within 10..=72, got {}",
                self.font_size_px
            )));
        }
        if !(1..=20).contains(&self.max_lines) {
            return Err(SetupError::InvalidConfig(format!(
                "overlay.max_lines must be within 1..=20, got {}",
                self.max_lines
            )));
        }
        if !OVERLAY_FONT_WEIGHT_RANGE.contains(&self.font_weight)
            || !self.font_weight.is_multiple_of(100)
        {
            return invalid("overlay.font_weight must be a multiple of 100 within 100..=900");
        }
        if !self.line_height.is_finite() || !OVERLAY_LINE_HEIGHT_RANGE.contains(&self.line_height) {
            return invalid("overlay.line_height must be finite and within 1.0..=2.5");
        }
        if !OVERLAY_OUTLINE_PX_RANGE.contains(&self.outline_px) {
            return invalid("overlay.outline_px must be within 0..=6");
        }
        if !OVERLAY_FADE_OUT_SECONDS_RANGE.contains(&self.fade_out_seconds) {
            return invalid("overlay.fade_out_seconds must be within 0..=300");
        }
        if self.width == 0 || self.height == 0 {
            return Err(SetupError::InvalidConfig(format!(
                "overlay dimensions must be non-zero, got {}x{}",
                self.width, self.height
            )));
        }
        Ok(())
    }
}

/// Top-level persistent user application configuration (`kotoha-settings.json`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AppSettings {
    /// Whether the first-run setup wizard has completed.
    pub first_run_completed: bool,
    /// Active speech recognition / source language.
    pub src_lang: LanguageCode,
    /// Active target translation language.
    pub tgt_lang: LanguageCode,
    /// Active translation backend configuration.
    pub translation_provider: TranslationProviderConfig,
    /// Custom TOML glossary selection and optional custom directory.
    pub glossary: GlossarySettings,
    /// Contextual STT hotword boosting score (`> 0.0`, default `1.5`).
    pub hotwords_score: f32,
    /// Subtitle overlay visual and geometry settings.
    pub overlay: OverlayStyleSettings,
    /// Optional manual Mumble plugin target directory override.
    pub custom_mumble_plugin_dir: Option<String>,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            first_run_completed: false,
            src_lang: default_lang("en"),
            tgt_lang: default_lang("ja"),
            translation_provider: TranslationProviderConfig::LocalModel {
                model_id: "fugumt-en-ja-int8".to_owned(),
                device: ComputeDevice::Auto,
                threads: None,
            },
            glossary: GlossarySettings::default(),
            hotwords_score: DEFAULT_HOTWORDS_SCORE,
            overlay: OverlayStyleSettings::default(),
            custom_mumble_plugin_dir: None,
        }
    }
}

impl AppSettings {
    /// Validates [`AppSettings`] invariants (finite `hotwords_score > 0`, overlay bounds, etc.).
    pub fn validate(&self) -> Result<(), SetupError> {
        if !self.hotwords_score.is_finite() || self.hotwords_score <= 0.0 {
            return Err(SetupError::InvalidConfig(format!(
                "hotwords_score must be finite and > 0.0, got {}",
                self.hotwords_score
            )));
        }
        self.overlay.validate()?;
        Ok(())
    }
}

/// Persistent JSON settings store writing settings atomically to `kotoha-settings.json`
/// (`0600` on Unix).
///
/// Clones share the legacy plaintext fields kept for a non-persistent secret store (see
/// [`Self::load`]), so a clone saves with the same rules.
#[derive(Debug, Clone)]
pub struct FileSettingsStore {
    settings_path: PathBuf,
    retained_legacy: Arc<Mutex<Option<RetainedLegacy>>>,
}

impl FileSettingsStore {
    /// Creates a [`FileSettingsStore`] reading/writing the exact file at `settings_path`.
    #[must_use]
    pub fn new(settings_path: impl Into<PathBuf>) -> Self {
        Self {
            settings_path: settings_path.into(),
            retained_legacy: Arc::new(Mutex::new(None)),
        }
    }

    fn retained(&self) -> MutexGuard<'_, Option<RetainedLegacy>> {
        self.retained_legacy
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Refuses (with [`LEGACY_SECRETS_LOCKED_MESSAGE`]) a change that would make legacy
    /// plaintext secrets kept in the settings file lose their meaning: another provider type,
    /// or another origin of the OpenAI-compatible `base_url`. Always `Ok` when nothing is kept.
    /// Callers check this before any side effect; [`Self::save`] checks it again.
    pub fn ensure_preserves_legacy_secrets(
        &self,
        settings: &AppSettings,
    ) -> Result<(), SetupError> {
        match self.retained().as_ref() {
            Some(retained) if !retained.allows(&settings.translation_provider) => Err(
                SetupError::InvalidConfig(LEGACY_SECRETS_LOCKED_MESSAGE.to_owned()),
            ),
            _ => Ok(()),
        }
    }

    /// `true` if the only durable copy of `kind` (or of a secret that changing `kind` clears)
    /// is a legacy plaintext field kept in the settings file. Setting or clearing it is then
    /// refused, because the value in the file would win again after a restart.
    #[must_use]
    pub fn retains_legacy_secret(&self, kind: ProviderSecretKind) -> bool {
        self.retained().as_ref().is_some_and(|retained| {
            let dependents = kind.dependent_refs_to_clear();
            retained
                .kinds
                .iter()
                .any(|kept| *kept == kind || dependents.iter().any(|dep| *dep == kept.secret_ref()))
        })
    }

    /// Creates a [`FileSettingsStore`] rooted in `config_dir` (`<config_dir>/kotoha-settings.json`).
    #[must_use]
    pub fn in_dir(config_dir: &Path) -> Self {
        Self::new(config_dir.join(SETTINGS_FILENAME))
    }

    /// Returns the settings JSON file path.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.settings_path
    }

    /// Saves `settings` safely: validates, serializes (settings hold no secrets) and writes
    /// atomically via unique `.tmp` sibling + `sync_all` + `0600` permissions (Unix) + `rename`.
    ///
    /// Legacy plaintext fields kept for a non-persistent secret store are written back verbatim
    /// into `translation_provider`; a change they would not survive is refused (see
    /// [`Self::ensure_preserves_legacy_secrets`]).
    pub fn save(&self, settings: &AppSettings) -> Result<(), SetupError> {
        settings.validate()?;

        let serialize_error = |err: serde_json::Error| {
            SetupError::InvalidConfig(format!("failed to serialize settings: {err}"))
        };
        let mut value = serde_json::to_value(settings).map_err(serialize_error)?;
        if let Some(retained) = self.retained().as_ref() {
            if !retained.allows(&settings.translation_provider) {
                return Err(SetupError::InvalidConfig(
                    LEGACY_SECRETS_LOCKED_MESSAGE.to_owned(),
                ));
            }
            retained.reinsert(&mut value)?;
        }
        let json = serde_json::to_string_pretty(&value).map_err(serialize_error)?;

        if let Some(parent) = self.settings_path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)?;
            }
        }

        let parent = self
            .settings_path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let file_name = self
            .settings_path
            .file_name()
            .and_then(|n| n.to_str())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                SetupError::InvalidConfig(format!(
                    "invalid settings file path '{}'",
                    self.settings_path.display()
                ))
            })?;

        let unique_id = next_temp_id();
        let tmp_path = parent.join(format!(
            ".{file_name}.{}.{unique_id}.tmp",
            std::process::id()
        ));
        let mut tmp_guard = TempFileCleanupGuard::new(tmp_path.clone());

        {
            let mut file = File::create(&tmp_path)?;
            file.write_all(json.as_bytes())?;
            file.write_all(b"\n")?;
            file.sync_all()?;
        }

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let perms = fs::Permissions::from_mode(0o600);
            fs::set_permissions(&tmp_path, perms)?;
        }

        fs::rename(&tmp_path, &self.settings_path)?;
        tmp_guard.disarm();
        Ok(())
    }

    /// Loads `kotoha-settings.json` (returning [`AppSettings::default`] if the file does not yet
    /// exist).
    ///
    /// Files written by older builds may embed plaintext `api_key` / `bearer_token` /
    /// `endpoint_url` values inside `translation_provider`. Those values are moved into
    /// `secrets` (placeholders and empty values are dropped) and the file is rewritten in the
    /// current secret-free shape, so loading never fails because of the legacy layout.
    ///
    /// The file is **not** rewritten (the plaintext stays where it already was) when `secrets`
    /// does not survive a restart ([`SecretWriter::persists_across_restarts`]) or when a value
    /// is longer than its cap (nothing is migrated then). [`Self::load_or_recover`] reports
    /// both cases. Without a persistent store, later saves write the plaintext fields back
    /// verbatim (and refuse changes that would make them meaningless); an over-long value
    /// blocks saving entirely, so a later save cannot drop the plaintext either way.
    pub fn load(&self, secrets: &dyn SecretWriter) -> Result<AppSettings, SetupError> {
        let raw = match fs::read_to_string(&self.settings_path) {
            Ok(contents) => contents,
            Err(err) if err.kind() == ErrorKind::NotFound => return Ok(AppSettings::default()),
            Err(err) => return Err(SetupError::Io(err)),
        };
        let (loaded, migration) = self.parse_settings(&raw, secrets)?;
        if migration.needs_rewrite() {
            self.save(&loaded)?;
        }
        Ok(loaded)
    }

    /// Parses, migrates legacy secrets of and validates `raw`. Returns the settings and the
    /// legacy migration outcome (whether the file needs rewriting or must be kept).
    fn parse_settings(
        &self,
        raw: &str,
        secrets: &dyn SecretWriter,
    ) -> Result<(AppSettings, LegacyMigration), SetupError> {
        let corrupted = |err: serde_json::Error| {
            SetupError::InvalidConfig(format!(
                "corrupted settings JSON at '{}': {err}",
                self.settings_path.display()
            ))
        };
        *self.retained() = None;
        let mut value: serde_json::Value = serde_json::from_str(raw).map_err(corrupted)?;
        let mut migration = migrate_legacy_provider_secrets(&mut value, secrets)?;
        let loaded: AppSettings = serde_json::from_value(value).map_err(corrupted)?;
        loaded.validate()?;
        if migration.retained == Some(LegacyRetention::NotPersistent) {
            *self.retained() = Some(RetainedLegacy {
                config: loaded.translation_provider.clone(),
                fields: std::mem::take(&mut migration.removed),
                kinds: migration.kinds.clone(),
            });
        }
        Ok((loaded, migration))
    }
}

/// Result of [`FileSettingsStore::load_or_recover`].
#[derive(Debug, Clone, PartialEq)]
pub struct SettingsLoadOutcome {
    /// Loaded settings, or [`AppSettings::default`] when the file could not be used.
    pub settings: AppSettings,
    /// User-safe notice (no file contents or secrets) when the stored file was unusable.
    pub notice: Option<String>,
    /// `true` when the existing file could neither be used nor safely set aside (unreadable, or
    /// the backup/removal failed), or when it still holds a legacy plaintext value over its
    /// length cap. The
    /// caller must then **not** save settings, or it would overwrite a file the user may still
    /// be able to recover, or drop the only copy of a key.
    pub save_blocked: bool,
}

impl SettingsLoadOutcome {
    const fn ok(settings: AppSettings, notice: Option<String>) -> Self {
        Self {
            settings,
            notice,
            save_blocked: false,
        }
    }

    fn blocked(notice: String) -> Self {
        Self {
            settings: AppSettings::default(),
            notice: Some(notice),
            save_blocked: true,
        }
    }
}

impl FileSettingsStore {
    /// Like [`Self::load`], but never fails startup.
    ///
    /// - A file that cannot be *read* (I/O or permission error, possibly transient) is left
    ///   untouched: defaults are returned with `save_blocked = true` and a notice.
    /// - A legacy file whose plaintext secrets cannot be moved safely (see [`Self::load`]) is
    ///   left untouched: its settings are returned with a notice, and `save_blocked = true` when
    ///   a value is over its cap (without a persistent store, saves keep the fields instead).
    /// - A file that was read but is corrupt, not valid JSON, out of range, written by a newer
    ///   version (unknown shape) or fails secret migration is copied to a uniquely named
    ///   `<file>.bak-<unix-seconds>[-<n>]` with secret fields scrubbed, then removed; defaults are
    ///   returned with a notice (provider secrets must be re-entered). If the backup or the
    ///   removal fails, `save_blocked = true` so the original is never overwritten.
    #[must_use]
    pub fn load_or_recover(&self, secrets: &dyn SecretWriter) -> SettingsLoadOutcome {
        let raw = match fs::read_to_string(&self.settings_path) {
            Ok(contents) => contents,
            Err(err) if err.kind() == ErrorKind::NotFound => {
                return SettingsLoadOutcome::ok(AppSettings::default(), None)
            }
            Err(_) => {
                return SettingsLoadOutcome::blocked(
                    "The settings file could not be read, so Kotoha started with default \
                     settings. The file was left untouched and changes will not be saved until \
                     it is readable and Kotoha is restarted."
                        .to_owned(),
                )
            }
        };

        match self.parse_settings(&raw, secrets) {
            Ok((loaded, migration)) => {
                if let Some(retention) = migration.retained {
                    // The file keeps the only copy of a plaintext value. Without a persistent
                    // store, saves write the fields back verbatim; an over-long value blocks
                    // saving entirely.
                    return SettingsLoadOutcome {
                        settings: loaded,
                        notice: Some(retention.notice().to_owned()),
                        save_blocked: retention == LegacyRetention::OverLengthCap,
                    };
                }
                let notice =
                    (migration.needs_rewrite() && self.save(&loaded).is_err()).then(|| {
                        "Legacy settings were loaded but the file could not be rewritten."
                            .to_owned()
                    });
                SettingsLoadOutcome::ok(loaded, notice)
            }
            Err(_) => match self.set_aside_unusable_file(&raw) {
                Ok(backup_name) => SettingsLoadOutcome::ok(
                    AppSettings::default(),
                    Some(format!(
                        "The settings file was corrupted or contained invalid values, so Kotoha \
                         started with default settings. The old file was kept as '{backup_name}' \
                         (API keys removed). Please review your settings and re-enter any API keys."
                    )),
                ),
                Err(()) => SettingsLoadOutcome::blocked(
                    "The settings file was corrupted and could not be backed up, so Kotoha \
                     started with default settings. The file was left untouched and changes \
                     will not be saved."
                        .to_owned(),
                ),
            },
        }
    }

    /// Writes a scrubbed copy of `raw` to a fresh backup file and removes the original.
    /// Returns the backup file name.
    fn set_aside_unusable_file(&self, raw: &str) -> Result<String, ()> {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let scrubbed = scrub_secrets_for_backup(raw);

        for attempt in 0_u32..1000 {
            let mut name = self.settings_path.as_os_str().to_os_string();
            if attempt == 0 {
                name.push(format!(".bak-{stamp}"));
            } else {
                name.push(format!(".bak-{stamp}-{attempt}"));
            }
            let backup_path = PathBuf::from(name);

            let mut options = fs::OpenOptions::new();
            options.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.mode(0o600);
            }
            match options.open(&backup_path) {
                Ok(mut file) => {
                    if file.write_all(scrubbed.as_bytes()).is_err() || file.sync_all().is_err() {
                        let _ = fs::remove_file(&backup_path);
                        return Err(());
                    }
                    if fs::remove_file(&self.settings_path).is_err() {
                        let _ = fs::remove_file(&backup_path);
                        return Err(());
                    }
                    return Ok(backup_path
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or("backup")
                        .to_owned());
                }
                Err(err) if err.kind() == ErrorKind::AlreadyExists => {}
                Err(_) => return Err(()),
            }
        }
        Err(())
    }
}

/// Keys that may hold plaintext secrets in files written by older builds.
const LEGACY_SECRET_FIELDS: [&str; 3] = ["api_key", "bearer_token", "endpoint_url"];

/// Returns `raw` with secret fields removed (valid JSON) or, for text that is not valid JSON,
/// with the value of every line mentioning a secret field redacted.
fn scrub_secrets_for_backup(raw: &str) -> String {
    // Fail closed: only content that parses as JSON with an object-shaped
    // `translation_provider` (or none at all) is kept, minus the secret fields.
    // Anything else (non-JSON, hand-edited, unexpected shapes) could hide a secret
    // in a form a line-based filter would miss, so its body is not copied.
    if let Ok(mut value) = serde_json::from_str::<serde_json::Value>(raw) {
        if let Some(root) = value.as_object_mut() {
            match root.get_mut("translation_provider") {
                Some(serde_json::Value::Object(provider)) => {
                    for field in LEGACY_SECRET_FIELDS {
                        provider.remove(field);
                    }
                }
                Some(_) => {
                    root.remove("translation_provider");
                }
                None => {}
            }
            if let Ok(text) = serde_json::to_string_pretty(&value) {
                return text;
            }
        }
    }
    "{\"_kotoha_backup_note\": \"original settings file was not valid JSON; its content was omitted from this backup so that no secret is copied\"}".to_owned()
}

/// Why a settings file holding legacy plaintext secrets was left unchanged on load.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LegacyRetention {
    /// The secret store does not survive a restart (no OS keychain): rewriting the file would
    /// lose the only durable copy of the keys. Saving still works, see [`RetainedLegacy`].
    NotPersistent,
    /// A value is longer than its cap ([`ProviderSecretKind::max_len`]) and cannot be stored.
    OverLengthCap,
}

impl LegacyRetention {
    /// User-safe notice (fixed text, never a value or a file excerpt).
    const fn notice(self) -> &'static str {
        match self {
            Self::NotPersistent => {
                "API keys saved by an older version of Kotoha were found in the settings file. \
                 The OS keychain is not available, so they are used for this session only and \
                 were left in the settings file so that they are not lost. Other settings are \
                 saved as usual, but the translation provider, its server and these keys cannot \
                 be changed until the OS keychain is available and Kotoha is restarted (the keys \
                 are then moved into the keychain)."
            }
            Self::OverLengthCap => {
                "The settings file saved by an older version of Kotoha contains an API key, \
                 token or URL that is longer than Kotoha accepts, so no key was moved into the \
                 OS keychain and the file was left unchanged. Settings changes will not be saved \
                 until you shorten or remove that value in the settings file and restart Kotoha."
            }
        }
    }
}

/// Fixed error for a change that would drop legacy plaintext secrets kept in the settings file
/// (see [`FileSettingsStore::ensure_preserves_legacy_secrets`]).
pub const LEGACY_SECRETS_LOCKED_MESSAGE: &str = "this change is not possible while API keys \
     saved by an older version of Kotoha are kept in the settings file (the OS keychain is not \
     available); make the OS keychain available and restart Kotoha first";

/// Legacy plaintext secret fields kept in the settings file for a store that does not persist.
///
/// Every later save writes the fields back verbatim into `translation_provider`, so the
/// plaintext stays exactly where it already was (it is never written anywhere else). Changes
/// that could not keep them meaningful are refused instead.
struct RetainedLegacy {
    /// Provider config loaded from the file (no secrets). The fields are only valid for it.
    config: TranslationProviderConfig,
    /// Removed field names and their raw JSON values (as JSON text, wrapped in [`Secret`]).
    fields: Vec<(String, Secret)>,
    /// Secrets whose only durable copy is in the file.
    kinds: Vec<ProviderSecretKind>,
}

impl std::fmt::Debug for RetainedLegacy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RetainedLegacy")
            .field("fields", &self.fields.len())
            .field("kinds", &self.kinds)
            .finish_non_exhaustive()
    }
}

impl RetainedLegacy {
    /// `true` if saving `config` keeps the fields meaningful: same provider and, for the
    /// OpenAI-compatible key, the same origin (otherwise the key would be bound to a new host
    /// on the next migration).
    fn allows(&self, config: &TranslationProviderConfig) -> bool {
        std::mem::discriminant(config) == std::mem::discriminant(&self.config)
            && config
                .secrets_invalidated_by_change_from(&self.config)
                .is_empty()
    }

    /// Writes the fields back into the serialized `translation_provider` object.
    fn reinsert(&self, value: &mut serde_json::Value) -> Result<(), SetupError> {
        let provider = value
            .get_mut("translation_provider")
            .and_then(serde_json::Value::as_object_mut)
            .ok_or_else(|| {
                SetupError::InvalidConfig("failed to keep legacy settings fields".to_owned())
            })?;
        for (name, raw) in &self.fields {
            let field: serde_json::Value = serde_json::from_str(raw.expose()).map_err(|_| {
                SetupError::InvalidConfig("failed to keep legacy settings fields".to_owned())
            })?;
            provider.insert(name.clone(), field);
        }
        Ok(())
    }
}

/// Outcome of [`migrate_legacy_provider_secrets`].
#[derive(Debug)]
struct LegacyMigration {
    /// Legacy secret fields were present (the parsed settings no longer contain them).
    found: bool,
    /// When set, the file must not be rewritten: it keeps the only copy of a plaintext value.
    retained: Option<LegacyRetention>,
    /// The removed fields with their raw JSON values, kept for [`LegacyRetention::NotPersistent`].
    removed: Vec<(String, Secret)>,
    /// Secrets that had a real value in the file.
    kinds: Vec<ProviderSecretKind>,
}

impl LegacyMigration {
    /// `true` when the file should be rewritten in the current secret-free shape.
    const fn needs_rewrite(&self) -> bool {
        self.found && self.retained.is_none()
    }
}

/// Moves legacy plaintext secret fields out of `translation_provider` into `secrets`.
///
/// The fields are always removed from `value` (the in-memory settings never carry them). Every
/// value is checked against its length cap first: if any is too long, nothing is written and
/// the file must be kept as is ([`LegacyRetention::OverLengthCap`]). When `secrets` does not
/// survive a restart, the values are used for this session only and the file is kept as well
/// ([`LegacyRetention::NotPersistent`]).
fn migrate_legacy_provider_secrets(
    value: &mut serde_json::Value,
    secrets: &dyn SecretWriter,
) -> Result<LegacyMigration, SetupError> {
    let mut outcome = LegacyMigration {
        found: false,
        retained: None,
        removed: Vec::new(),
        kinds: Vec::new(),
    };
    let Some(provider) = value
        .get_mut("translation_provider")
        .and_then(serde_json::Value::as_object_mut)
    else {
        return Ok(outcome);
    };
    let kind = provider
        .get("type")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default()
        .to_owned();

    let mappings: &[(&str, Option<ProviderSecretKind>)] = match kind.as_str() {
        "open_ai_compatible" | "openai_compatible" => &[
            ("api_key", Some(ProviderSecretKind::OpenAiApiKey)),
            ("bearer_token", None),
            ("endpoint_url", None),
        ],
        "deep_l" | "deepl" => &[
            ("api_key", Some(ProviderSecretKind::DeepLApiKey)),
            ("bearer_token", None),
            ("endpoint_url", None),
        ],
        "google_cloud" => &[
            ("api_key", Some(ProviderSecretKind::GoogleCloudApiKey)),
            ("bearer_token", None),
            ("endpoint_url", None),
        ],
        "gas_webhook" => &[
            ("api_key", None),
            ("bearer_token", Some(ProviderSecretKind::GasBearerToken)),
            ("endpoint_url", Some(ProviderSecretKind::GasEndpointUrl)),
        ],
        _ => &[
            ("api_key", None),
            ("bearer_token", None),
            ("endpoint_url", None),
        ],
    };

    // Endpoint first, so a legacy bearer token written afterwards is not cleared by the
    // "new endpoint invalidates the token" rule applied by the application layer.
    let mut pending: Vec<(ProviderSecretKind, Secret)> = Vec::new();
    for (field, target) in mappings.iter().rev() {
        let Some(old) = provider.remove(*field) else {
            continue;
        };
        outcome.found = true;
        outcome
            .removed
            .push(((*field).to_owned(), Secret::new(old.to_string())));
        let text = old.as_str().map(str::trim).unwrap_or_default();
        if let Some(kind) = target {
            if !text.is_empty() && text != LEGACY_SECRET_SENTINEL {
                pending.push((*kind, Secret::new(text)));
            }
        }
    }
    outcome.kinds = pending.iter().map(|(kind, _)| *kind).collect();

    // Check every cap before writing anything, so an over-long value never leaves a partial
    // migration behind and the plaintext stays where it was.
    if pending
        .iter()
        .any(|(kind, secret)| secret.expose().len() > kind.max_len())
    {
        eprintln!(
            "warning: a legacy provider secret in the settings file exceeds the length limit; \
             nothing was migrated and the settings file was left unchanged"
        );
        outcome.retained = Some(LegacyRetention::OverLengthCap);
        return Ok(outcome);
    }

    let has_values = !pending.is_empty();
    for (kind, secret) in pending {
        if kind == ProviderSecretKind::OpenAiApiKey {
            write_openai_key_with_origin(provider, secret, secrets)?;
        } else {
            secrets.set(&kind.secret_ref(), secret)?;
        }
    }

    if has_values && !secrets.persists_across_restarts() {
        eprintln!(
            "warning: the OS keychain is unavailable; legacy provider secrets are used for this \
             session only and the settings file was left unchanged"
        );
        outcome.retained = Some(LegacyRetention::NotPersistent);
    }
    Ok(outcome)
}

/// Stores a migrated OpenAI-compatible key bound to the origin of the legacy `base_url`, so the
/// key keeps working for the host it was entered for.
///
/// The writes are ordered so that every failure leaves the key unusable without any cleanup:
/// the old origin record is deleted first, then the key is written, then the new origin. A
/// failure therefore leaves either no origin record or the correct one, never a new key next to
/// a stale origin. Without a parseable `base_url` no origin is recorded and the key is never
/// sent (fail closed).
fn write_openai_key_with_origin(
    provider: &serde_json::Map<String, serde_json::Value>,
    key: Secret,
    secrets: &dyn SecretWriter,
) -> Result<(), SetupError> {
    let origin_ref = SecretRef::openai_api_key_origin();
    secrets.delete(&origin_ref)?;
    secrets.set(&SecretRef::openai_api_key(), key)?;
    if let Some(origin) = provider
        .get("base_url")
        .and_then(serde_json::Value::as_str)
        .and_then(url_origin)
    {
        secrets.set(&origin_ref, Secret::new(origin))?;
    }
    Ok(())
}

fn default_lang(code: &str) -> LanguageCode {
    LanguageCode::try_from(code.to_owned()).unwrap_or_else(|_| {
        // Fallback only used if a caller passes an unexpected code; "en" is guaranteed valid.
        serde_json::from_str::<LanguageCode>("\"en\"").unwrap_or_else(|_| {
            // Avoid panic! lint by building via serde Value fallback only on impossible failure.
            LanguageCode::new("en")
                .into_iter()
                .next()
                .unwrap_or_else(|| default_lang("en"))
        })
    })
}

fn next_temp_id() -> u64 {
    static NEXT_ID: AtomicU64 = AtomicU64::new(1);
    NEXT_ID.fetch_add(1, Ordering::Relaxed)
}

struct TempFileCleanupGuard {
    path: PathBuf,
    armed: bool,
}

impl TempFileCleanupGuard {
    const fn new(path: PathBuf) -> Self {
        Self { path, armed: true }
    }

    const fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for TempFileCleanupGuard {
    fn drop(&mut self) {
        if self.armed {
            let _ = fs::remove_file(&self.path);
        }
    }
}
