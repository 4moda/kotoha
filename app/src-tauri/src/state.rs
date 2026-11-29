//! Application state, DTO serialization parity with `app/ui/src/services/tauriBridge.ts`,
//! and helpers for settings persistence, glossary profile loading, and embedded plugin extraction.

use std::collections::{HashMap, HashSet, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use kotoha_core::application::{GlossaryManager, TranslatorManager};
use kotoha_core::domain::{
    default_model_catalog, url_origin, CoreError, GlossaryProfile, GlossaryRepository,
    GlossarySettings, LanguageCode, ModelProfile, ProviderSecretKind, Secret, SecretRef,
    SecretStore, SecretWriter, SubtitleEntry, TranslationProviderConfig, Translator,
    TranslatorFactory,
};
use kotoha_core::infrastructure::{MockTranslator, TomlGlossaryRepository};
use kotoha_protocol::resolve_endpoint;
use kotoha_setup::{
    cleanup_stale_part_files, discover_mumble_plugin_dirs, plugin_filename, AppSettings,
    DownloadPhase, DownloadProgress, FileSettingsStore, MumblePluginDirKind, OverlayFontFamily,
    OverlayStyleSettings, PluginInstallOutcome, TargetPlatform, LEGACY_SECRETS_LOCKED_MESSAGE,
};
use kotoha_translate_http::HttpTranslatorFactory;
use kotoha_translate_local::LocalNmtTranslatorFactory;
use serde::{Deserialize, Serialize};
use tokio::sync::{watch, Mutex, RwLock};
use tokio::task::spawn_blocking;
use ts_rs::TS;

use crate::secrets::{
    openai_key_origin_mismatch, openai_key_origin_mismatch_notice, AppSecretStore,
    OriginBoundSecrets,
};

/// Maximum number of recent subtitle entries kept in memory for initial UI hydration.
pub const MAX_RECENT_SUBTITLES: usize = 64;

/// Tauri event name for 3-stage subtitle updates (`kotoha://subtitle`).
pub const EVENT_SUBTITLE: &str = "kotoha://subtitle";

/// Tauri event name for IPC connection state updates (`kotoha://connection-status`).
pub const EVENT_CONNECTION_STATUS: &str = "kotoha://connection-status";

/// Tauri event name for model download progress (`kotoha://download-progress`).
pub const EVENT_DOWNLOAD_PROGRESS: &str = "kotoha://download-progress";

/// Tauri event name for overlay lock changes (`kotoha://overlay-lock-changed`).
pub const EVENT_OVERLAY_LOCK_CHANGED: &str = "kotoha://overlay-lock-changed";

/// Tauri event name for overlay style updates (`kotoha://overlay-style-changed`).
pub const EVENT_OVERLAY_STYLE_CHANGED: &str = "kotoha://overlay-style-changed";

/// Embedded Mumble shared library bytes injected at compile time via `build.rs`.
const EMBEDDED_MUMBLE_PLUGIN: &[u8] =
    include_bytes!(concat!(env!("OUT_DIR"), "/embedded_mumble_plugin.bin"));

/// Returns the compile-time embedded Mumble plugin bytes if non-empty.
#[must_use]
pub const fn embedded_mumble_plugin_bytes() -> Option<&'static [u8]> {
    if EMBEDDED_MUMBLE_PLUGIN.is_empty() {
        None
    } else {
        Some(EMBEDDED_MUMBLE_PLUGIN)
    }
}

/// Host operating system identifier exported to TypeScript as `HostOsPlatform`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum HostOsPlatform {
    /// Microsoft Windows.
    Windows,
    /// Apple macOS.
    Macos,
    /// Linux.
    Linux,
}

impl HostOsPlatform {
    /// Returns the current host platform.
    #[must_use]
    pub const fn current() -> Self {
        if cfg!(target_os = "windows") {
            Self::Windows
        } else if cfg!(target_os = "macos") {
            Self::Macos
        } else {
            Self::Linux
        }
    }

    /// Maps [`TargetPlatform`] to [`HostOsPlatform`].
    #[must_use]
    pub const fn from_target_platform(platform: TargetPlatform) -> Self {
        match platform {
            TargetPlatform::Windows => Self::Windows,
            TargetPlatform::MacOs => Self::Macos,
            TargetPlatform::Linux => Self::Linux,
        }
    }
}

/// IPC connection lifecycle state exported to TypeScript as `ConnectionState`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum ConnectionState {
    /// Plugin is actively connected and sending frames or heartbeats.
    Connected,
    /// Connection dropped and awaiting reconnect.
    Reconnecting,
    /// No active plugin connected.
    Disconnected,
}

/// IPC connection snapshot exported to TypeScript as `ConnectionStatus`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(rename = "ConnectionStatus")]
pub struct ConnectionStatusDto {
    /// Lifecycle state (`connected` | `reconnecting` | `disconnected`).
    pub state: ConnectionState,
    /// Source application name (e.g., `"mumble"`).
    pub source: String,
    /// Reported plugin version from `Hello`, or `null`.
    pub plugin_version: Option<String>,
    /// Active IPC endpoint string.
    pub endpoint: String,
    /// Number of currently tracked speakers across active sources.
    pub active_speakers: usize,
    /// Cumulative dropped frames reported by `SourceSessionManager`.
    pub dropped_frames: u64,
    /// Milliseconds elapsed since the last observed heartbeat/activity, or `null`.
    pub last_heartbeat_ms: Option<u64>,
}

impl ConnectionStatusDto {
    /// Creates an initial disconnected snapshot for `endpoint`.
    #[must_use]
    pub fn disconnected(endpoint: impl Into<String>) -> Self {
        Self {
            state: ConnectionState::Disconnected,
            source: "mumble".to_owned(),
            plugin_version: None,
            endpoint: endpoint.into(),
            active_speakers: 0,
            dropped_frames: 0,
            last_heartbeat_ms: None,
        }
    }
}

/// Overlay display options exported to TypeScript as `OverlayDisplayOptions`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(rename = "OverlayDisplayOptions")]
pub struct OverlayDisplayOptionsDto {
    /// Maximum rendered subtitle text lines (`1..=20`); the subtitle region is fixed to this
    /// many lines.
    pub max_lines: u8,
    /// Whether to show original source text above the translated text.
    pub show_source_text: bool,
    /// Whether to prefix each utterance with the speaker name (in the speaker colour).
    pub show_speaker_name: bool,
    /// Whether the overlay window ignores cursor events (click-through).
    pub locked: bool,
    /// Subtitle font size in pixels (`10..=72`).
    pub font_size_px: u16,
    /// Subtitle font family preset.
    pub font_family: OverlayFontFamily,
    /// Subtitle font weight (`100..=900`, multiples of 100).
    pub font_weight: u16,
    /// Line height as a multiple of the font size (`1.0..=2.5`).
    pub line_height: f32,
    /// Text outline width in pixels (`0..=6`, `0` = drop shadow only).
    pub outline_px: u8,
    /// Overlay background opacity in `0.0..=1.0`.
    pub background_opacity: f32,
    /// Seconds without new speech before subtitles fade out (`0..=300`, `0` = never).
    pub fade_out_seconds: u16,
}

impl From<&OverlayStyleSettings> for OverlayDisplayOptionsDto {
    fn from(value: &OverlayStyleSettings) -> Self {
        Self {
            max_lines: value.max_lines,
            show_source_text: value.show_source_text,
            show_speaker_name: value.show_speaker_name,
            locked: value.locked,
            font_size_px: value.font_size_px,
            font_family: value.font_family,
            font_weight: value.font_weight,
            line_height: value.line_height,
            outline_px: value.outline_px,
            background_opacity: value.opacity,
            fade_out_seconds: value.fade_out_seconds,
        }
    }
}

/// Logical pixels the overlay window needs around the subtitle region.
///
/// 28px top padding (room for the unlock hint) + 12px bottom padding + the box's 2 x 10px padding
/// and 2 x 1px border. Keep in sync with `.pure-overlay-shell` / `.subtitle-overlay` in
/// `app/ui/src/styles.css`.
pub const OVERLAY_WINDOW_CHROME_PX: f64 = 62.0;

/// Logical height of the overlay window for `options`: the fixed subtitle region
/// (`max_lines` lines of `font_size_px * line_height`) plus [`OVERLAY_WINDOW_CHROME_PX`].
#[must_use]
pub fn overlay_window_height(options: &OverlayDisplayOptionsDto) -> f64 {
    let line_px = f64::from(options.font_size_px) * f64::from(options.line_height);
    // `line_height` is an f32 (1.4 -> 1.39999998); round to 1/1000 px before ceil so float noise
    // never adds a pixel.
    let region = (f64::from(options.max_lines) * line_px * 1000.0).round() / 1000.0;
    region.ceil() + OVERLAY_WINDOW_CHROME_PX
}

/// Partial overlay style patch exported to TypeScript as `OverlayStyleUpdateInput`.
#[derive(Debug, Clone, Default, PartialEq, Deserialize, Serialize, TS)]
#[ts(optional_fields)]
pub struct OverlayStyleUpdateInput {
    /// Updated maximum rendered lines.
    pub max_lines: Option<u8>,
    /// Updated source-text visibility flag.
    pub show_source_text: Option<bool>,
    /// Updated speaker-name visibility flag.
    pub show_speaker_name: Option<bool>,
    /// Updated click-through lock state.
    pub locked: Option<bool>,
    /// Updated font size in pixels.
    pub font_size_px: Option<u16>,
    /// Updated font family preset.
    pub font_family: Option<OverlayFontFamily>,
    /// Updated font weight.
    pub font_weight: Option<u16>,
    /// Updated line height multiple.
    pub line_height: Option<f32>,
    /// Updated text outline width in pixels.
    pub outline_px: Option<u8>,
    /// Updated background opacity.
    pub background_opacity: Option<f32>,
    /// Updated auto-fade delay in seconds.
    pub fade_out_seconds: Option<u16>,
}

/// Glossary profile summary exported to TypeScript as `GlossaryProfileSummary`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(rename = "GlossaryProfileSummary")]
pub struct GlossaryProfileSummaryDto {
    /// Stable profile slug ID.
    pub id: String,
    /// Profile display name.
    pub name: String,
    /// Source language code.
    pub src_lang: String,
    /// Target language code.
    pub tgt_lang: String,
    /// Number of terms defined in `[terms]`.
    pub term_count: usize,
    /// Whether this profile is currently enabled.
    pub enabled: bool,
    /// Optional relative or full file path.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub file_path: Option<String>,
}

/// Glossary settings state exported to TypeScript as `GlossarySettingsState`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(rename = "GlossarySettingsState")]
pub struct GlossarySettingsStateDto {
    /// All loaded glossary profiles.
    pub profiles: Vec<GlossaryProfileSummaryDto>,
    /// Enabled profile names in priority order.
    pub enabled_profiles: Vec<String>,
    /// STT hotword boost score.
    pub hotwords_score: f32,
    /// Configured glossary directory path, or `null`.
    pub glossary_dir: Option<String>,
}

/// Plugin install status exported to TypeScript as `PluginInstallStatus`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum PluginInstallStatus {
    /// Newly installed or updated on disk.
    Installed,
    /// Existing target already matched SHA-256.
    AlreadyUpToDate,
    /// Target file was locked by a running Mumble process.
    LockedByRunningApp,
    /// Plugin binary or target directory was not found.
    NotFound,
    /// Unexpected I/O or configuration error.
    Error,
}

/// Plugin installation result exported to TypeScript as `PluginInstallResult`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(rename = "PluginInstallResult")]
pub struct PluginInstallResultDto {
    /// Outcome status code.
    pub status: PluginInstallStatus,
    /// Target host OS platform.
    pub platform: HostOsPlatform,
    /// Resolved target plugin directory path.
    pub target_path: String,
    /// Discovered candidate plugin directory paths.
    pub detected_paths: Vec<String>,
    /// Whether a Flatpak Mumble installation was detected.
    pub is_flatpak: bool,
    /// Flatpak sandbox socket guidance when `is_flatpak == true`.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub flatpak_hint: Option<String>,
    /// Human-readable status message.
    pub message: String,
}

/// Model download lifecycle status exported to TypeScript as `ModelDownloadStatus`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum ModelDownloadStatus {
    /// Download idle.
    Idle,
    /// Connecting or streaming bytes to `.part`.
    Downloading,
    /// Computing SHA-256 and renaming atomically.
    VerifyingSha256,
    /// SHA-256 verification succeeded.
    Verified,
    /// Download or verification failed.
    Failed,
}

/// Download progress event exported to TypeScript as `DownloadProgressEvent`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(rename = "DownloadProgressEvent")]
pub struct DownloadProgressEventDto {
    /// Catalog model ID.
    pub model_id: String,
    /// Bytes downloaded so far.
    pub bytes_downloaded: u64,
    /// Expected total bytes.
    pub total_bytes: u64,
    /// Current download status.
    pub status: ModelDownloadStatus,
    /// `true` once SHA-256 verification passes.
    pub sha256_verified: bool,
    /// Optional error message when `status == failed`.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub error_message: Option<String>,
}

impl DownloadProgressEventDto {
    /// Maps a [`DownloadProgress`] update emitted by `kotoha-setup` into the UI event schema.
    #[must_use]
    pub fn from_setup_progress(progress: &DownloadProgress, fallback_total_bytes: u64) -> Self {
        let total_bytes = progress.total_bytes.unwrap_or(fallback_total_bytes);
        let (status, sha256_verified) = match progress.phase {
            DownloadPhase::Connecting | DownloadPhase::Downloading => {
                (ModelDownloadStatus::Downloading, false)
            }
            DownloadPhase::Verifying => (ModelDownloadStatus::VerifyingSha256, false),
            DownloadPhase::Completed => (ModelDownloadStatus::Verified, true),
        };
        Self {
            model_id: progress.model_id.clone(),
            bytes_downloaded: progress.bytes_downloaded,
            total_bytes,
            status,
            sha256_verified,
            error_message: None,
        }
    }
}

/// "Is configured" flags for every provider secret. The UI never receives secret values; it can
/// only write them (`set_provider_secret`) or clear them (`clear_provider_secret`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[allow(clippy::struct_excessive_bools)]
#[ts(rename = "SecretStatus")]
pub struct SecretStatusDto {
    /// OpenAI-compatible API key is stored.
    pub openai_api_key: bool,
    /// `DeepL` API key is stored.
    pub deepl_api_key: bool,
    /// Google Cloud API key is stored.
    pub google_cloud_api_key: bool,
    /// GAS / webhook endpoint URL is stored.
    pub gas_endpoint_url: bool,
    /// GAS / webhook bearer token is stored.
    pub gas_bearer_token: bool,
}

impl SecretStatusDto {
    /// Flags for `store` while `config` is active. An OpenAI-compatible key stored for another
    /// origin than the active `base_url` reads as not configured (it is never sent).
    fn from_store(store: &dyn SecretStore, config: &TranslationProviderConfig) -> Self {
        let flag = |kind: ProviderSecretKind| store.is_configured(&kind.secret_ref());
        Self {
            openai_api_key: flag(ProviderSecretKind::OpenAiApiKey)
                && !openai_key_origin_mismatch(store, config),
            deepl_api_key: flag(ProviderSecretKind::DeepLApiKey),
            google_cloud_api_key: flag(ProviderSecretKind::GoogleCloudApiKey),
            gas_endpoint_url: flag(ProviderSecretKind::GasEndpointUrl),
            gas_bearer_token: flag(ProviderSecretKind::GasBearerToken),
        }
    }
}

/// Whether the configured translation provider could actually be built, matching
/// `TranslatorStatus` (generated TypeScript type). Carries user-safe text only (no secrets).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "state", rename_all = "snake_case")]
#[ts(rename = "TranslatorStatus")]
pub enum TranslatorStatusDto {
    /// The configured provider is active.
    Ok,
    /// The configured provider is not active; placeholder (mock) translations are produced.
    Error {
        /// User-safe explanation.
        reason: String,
    },
}

impl TranslatorStatusDto {
    fn error(reason: impl Into<String>) -> Self {
        Self::Error {
            reason: reason.into(),
        }
    }
}

/// Full runtime snapshot exported to TypeScript as `AppRuntimeState`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(rename = "AppRuntimeState")]
pub struct AppRuntimeStateDto {
    /// Active source language code.
    pub src_lang: String,
    /// Active target language code.
    pub tgt_lang: String,
    /// Active translation provider configuration (contains no secrets).
    pub provider: TranslationProviderConfig,
    /// Which provider secrets are stored (booleans only; values are write-only).
    pub secrets: SecretStatusDto,
    /// Whether the configured provider is actually in use or a placeholder translator is active.
    pub translator_status: TranslatorStatusDto,
    /// Notice shown when the settings file was unusable and defaults were loaded instead, when
    /// secrets cannot be persisted (no OS keychain), or when the stored OpenAI-compatible key
    /// belongs to another origin. Several notices are joined with a blank line.
    pub settings_notice: Option<String>,
    /// Current overlay display configuration.
    pub overlay_options: OverlayDisplayOptionsDto,
    /// Whether the overlay window is currently visible.
    pub overlay_visible: bool,
    /// Current glossary profiles, selection, and STT hotwords boost score.
    pub glossary: GlossarySettingsStateDto,
    /// Current IPC connection status.
    pub connection: ConnectionStatusDto,
    /// Recent subtitle cards for initial window hydration.
    pub subtitles: Vec<SubtitleEntry>,
    /// Selectable model catalog (parsed from the built-in manifest).
    pub model_catalog: Vec<ModelProfile>,
    /// Whether the first-run setup wizard has been completed.
    pub wizard_completed: bool,
    /// Current host OS platform.
    pub platform: HostOsPlatform,
    /// Auto-detected Mumble plugin directories.
    pub detected_mumble_paths: Vec<String>,
    /// Whether Flatpak Mumble was detected on Linux.
    pub is_flatpak_mumble: bool,
}

/// Discovered Mumble plugin environment paths.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DetectedMumblePaths {
    /// Formatted/displayable candidate directory paths.
    pub paths: Vec<String>,
    /// Whether a Flatpak Mumble installation was detected.
    pub is_flatpak: bool,
}

/// Shared Tauri application state managing configuration, translation, glossary, and IPC state.
pub struct AppState {
    settings: RwLock<AppSettings>,
    settings_store: FileSettingsStore,
    secret_store: Arc<AppSecretStore>,
    translator_manager: Arc<TranslatorManager>,
    translator_status: RwLock<TranslatorStatusDto>,
    settings_notice: Option<String>,
    /// `true` when the existing settings file could not be used or set aside; saving is refused
    /// so the file is never overwritten (see [`kotoha_setup::SettingsLoadOutcome::save_blocked`]).
    settings_save_blocked: bool,
    language_pair_tx: watch::Sender<(LanguageCode, LanguageCode)>,
    glossary_manager: Arc<RwLock<GlossaryManager>>,
    glossary_file_paths: RwLock<GlossaryFilePaths>,
    connection_status: RwLock<ConnectionStatusDto>,
    overlay_visible: RwLock<bool>,
    subtitles: Mutex<VecDeque<SubtitleEntry>>,
    models_root_dir: PathBuf,
    default_glossary_dir: PathBuf,
    detected_mumble_paths: RwLock<Vec<String>>,
    is_flatpak_mumble: RwLock<bool>,
    settings_write_mutex: Mutex<()>,
}

impl AppState {
    /// Initializes [`AppState`] rooted under `data_dir` (loading persisted sanitized settings and
    /// TOML glossary profiles if present).
    ///
    /// A corrupt or out-of-range settings file never prevents startup: it is backed up, defaults
    /// are used and [`AppRuntimeStateDto::settings_notice`] tells the UI. A provider that cannot
    /// be built is reported through [`AppRuntimeStateDto::translator_status`]; a placeholder
    /// translator keeps the pipeline alive, but the UI is told it is not the configured one.
    ///
    /// Provider secrets are stored in the OS keychain ([`AppSecretStore::open_os_keychain`]);
    /// without a usable keychain they are kept in memory and the snapshot carries a notice.
    pub fn new(data_dir: impl Into<PathBuf>) -> Result<Self, String> {
        Self::with_secret_store(data_dir, AppSecretStore::open_os_keychain())
    }

    /// Like [`Self::new`], but with an explicit secret store (tests inject a memory-only store
    /// or a fake keychain backend so the real OS keychain is never touched).
    pub fn with_secret_store(
        data_dir: impl Into<PathBuf>,
        secret_store: AppSecretStore,
    ) -> Result<Self, String> {
        let data_root = data_dir.into();
        let settings_store = FileSettingsStore::in_dir(&data_root);
        let secret_store = Arc::new(secret_store);
        let loaded = settings_store.load_or_recover(secret_store.as_ref());
        let settings = loaded.settings;

        let models_root_dir = data_root.join("models");
        let default_glossary_dir = resolve_default_glossary_dir(&data_root);
        let removed = cleanup_stale_part_files(&models_root_dir);
        if removed > 0 {
            eprintln!("removed {removed} stale model download file(s)");
        }

        let factory = build_translator_factory(&models_root_dir, secret_store.clone());
        let (translator, status): (Arc<dyn Translator>, TranslatorStatusDto) =
            match factory.create(&settings.translation_provider) {
                Ok(translator) => (translator, TranslatorStatusDto::Ok),
                Err(_) => (
                    Arc::new(MockTranslator::new(
                        "mock",
                        format!("[{}] ", settings.tgt_lang.as_str()),
                    )),
                    TranslatorStatusDto::error(describe_provider_unavailable(
                        &settings.translation_provider,
                        secret_store.as_ref(),
                    )),
                ),
            };
        let translator_manager = Arc::new(TranslatorManager::new(
            translator,
            settings.translation_provider.clone(),
        ));

        Self::finish_init(
            settings,
            loaded.notice,
            loaded.save_blocked,
            status,
            settings_store,
            secret_store,
            translator_manager,
            models_root_dir,
            default_glossary_dir,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn finish_init(
        settings: AppSettings,
        settings_notice: Option<String>,
        settings_save_blocked: bool,
        translator_status: TranslatorStatusDto,
        settings_store: FileSettingsStore,
        secret_store: Arc<AppSecretStore>,
        translator_manager: Arc<TranslatorManager>,
        models_root_dir: PathBuf,
        default_glossary_dir: PathBuf,
    ) -> Result<Self, String> {
        let (glossary_manager, file_paths) =
            load_glossary_manager(&settings, &default_glossary_dir)?;

        let detected = detect_mumble_environment(settings.custom_mumble_plugin_dir.as_deref());
        let endpoint = resolve_endpoint();
        let (language_pair_tx, _) =
            watch::channel((settings.src_lang.clone(), settings.tgt_lang.clone()));

        Ok(Self {
            settings: RwLock::new(settings),
            settings_store,
            secret_store,
            translator_manager,
            translator_status: RwLock::new(translator_status),
            settings_notice,
            settings_save_blocked,
            language_pair_tx,
            glossary_manager: Arc::new(RwLock::new(glossary_manager)),
            glossary_file_paths: RwLock::new(file_paths),
            connection_status: RwLock::new(ConnectionStatusDto::disconnected(endpoint)),
            overlay_visible: RwLock::new(true),
            subtitles: Mutex::new(VecDeque::with_capacity(MAX_RECENT_SUBTITLES)),
            models_root_dir,
            default_glossary_dir,
            detected_mumble_paths: RwLock::new(detected.paths),
            is_flatpak_mumble: RwLock::new(detected.is_flatpak),
            settings_write_mutex: Mutex::new(()),
        })
    }

    /// Subscribes to `(src_lang, tgt_lang)` changes so the running pipeline can be reconfigured.
    #[must_use]
    pub fn subscribe_language_pair(&self) -> watch::Receiver<(LanguageCode, LanguageCode)> {
        self.language_pair_tx.subscribe()
    }

    /// Returns the shared [`TranslatorManager`].
    #[must_use]
    pub const fn translator_manager(&self) -> &Arc<TranslatorManager> {
        &self.translator_manager
    }

    /// Returns the shared [`GlossaryManager`] handle.
    #[must_use]
    pub const fn glossary_manager(&self) -> &Arc<RwLock<GlossaryManager>> {
        &self.glossary_manager
    }

    /// Returns the directory storing downloaded local translation models.
    #[must_use]
    pub fn models_root_dir(&self) -> &Path {
        &self.models_root_dir
    }

    /// Returns the default TOML glossary directory.
    #[must_use]
    pub fn default_glossary_dir(&self) -> &Path {
        &self.default_glossary_dir
    }

    /// Builds the translator factory targeting `self.models_root_dir` that resolves provider
    /// secrets from this state's secret store. The OpenAI-compatible key is handed out only when
    /// its recorded origin matches the `base_url` of the config passed to `create` (checked at
    /// `create` time, for that config).
    #[must_use]
    pub fn translator_factory(&self) -> Arc<dyn TranslatorFactory> {
        Arc::new(build_translator_factory(
            &self.models_root_dir,
            self.secret_store.clone(),
        ))
    }

    /// `true` when provider secrets are saved in the OS keychain and survive a restart.
    #[must_use]
    pub fn secrets_persistent(&self) -> bool {
        self.secret_store.is_persistent()
    }

    /// All notices for the UI (settings recovery, secret persistence, key origin), joined.
    fn combined_notice(&self, config: &TranslationProviderConfig) -> Option<String> {
        let origin_notice = match config {
            TranslationProviderConfig::OpenAiCompatible { base_url, .. }
                if openai_key_origin_mismatch(self.secret_store.as_ref(), config) =>
            {
                Some(openai_key_origin_mismatch_notice(base_url))
            }
            _ => None,
        };
        let notices: Vec<&str> = [
            self.settings_notice.as_deref(),
            self.secret_store.persistence_notice(),
            origin_notice.as_deref(),
        ]
        .into_iter()
        .flatten()
        .collect();
        (!notices.is_empty()).then(|| notices.join("\n\n"))
    }

    /// Returns the full runtime snapshot serialized for the React UI (`get_app_state`).
    pub async fn snapshot(&self) -> AppRuntimeStateDto {
        let settings = self.settings.read().await.clone();
        let overlay_options = OverlayDisplayOptionsDto::from(&settings.overlay);
        let overlay_visible = *self.overlay_visible.read().await;
        let glossary = self.glossary_snapshot(&settings).await;
        let connection = self.connection_status.read().await.clone();
        let subtitles = self.subtitles.lock().await.iter().cloned().collect();
        let detected_mumble_paths = self.detected_mumble_paths.read().await.clone();
        let is_flatpak_mumble = *self.is_flatpak_mumble.read().await;

        AppRuntimeStateDto {
            src_lang: settings.src_lang.as_str().to_owned(),
            tgt_lang: settings.tgt_lang.as_str().to_owned(),
            provider: settings.translation_provider.clone(),
            secrets: SecretStatusDto::from_store(
                self.secret_store.as_ref(),
                &settings.translation_provider,
            ),
            translator_status: self.translator_status.read().await.clone(),
            settings_notice: self.combined_notice(&settings.translation_provider),
            overlay_options,
            overlay_visible,
            glossary,
            connection,
            subtitles,
            model_catalog: default_model_catalog(),
            wizard_completed: settings.first_run_completed,
            platform: HostOsPlatform::current(),
            detected_mumble_paths,
            is_flatpak_mumble,
        }
    }

    /// Updates and persists the overlay click-through lock flag.
    pub async fn set_overlay_locked(
        &self,
        locked: bool,
    ) -> Result<OverlayDisplayOptionsDto, String> {
        self.update_overlay_style(OverlayStyleUpdateInput {
            locked: Some(locked),
            ..Default::default()
        })
        .await
    }

    /// Updates and returns overlay visibility state.
    pub async fn set_overlay_visible(&self, visible: Option<bool>) -> bool {
        let mut guard = self.overlay_visible.write().await;
        let next = visible.unwrap_or(!*guard);
        *guard = next;
        next
    }

    /// Updates overlay styling preferences, validates bounds, and persists sanitized settings.
    pub async fn update_overlay_style(
        &self,
        style: OverlayStyleUpdateInput,
    ) -> Result<OverlayDisplayOptionsDto, String> {
        let _write_tx = self.settings_write_mutex.lock().await;
        let mut next = {
            let guard = self.settings.read().await;
            guard.clone()
        };

        if let Some(max_lines) = style.max_lines {
            next.overlay.max_lines = max_lines;
        }
        if let Some(show_source_text) = style.show_source_text {
            next.overlay.show_source_text = show_source_text;
        }
        if let Some(locked) = style.locked {
            next.overlay.locked = locked;
        }
        if let Some(font_size_px) = style.font_size_px {
            next.overlay.font_size_px = font_size_px;
        }
        if let Some(background_opacity) = style.background_opacity {
            next.overlay.opacity = background_opacity;
        }
        if let Some(show_speaker_name) = style.show_speaker_name {
            next.overlay.show_speaker_name = show_speaker_name;
        }
        if let Some(font_family) = style.font_family {
            next.overlay.font_family = font_family;
        }
        if let Some(font_weight) = style.font_weight {
            next.overlay.font_weight = font_weight;
        }
        if let Some(line_height) = style.line_height {
            next.overlay.line_height = line_height;
        }
        if let Some(outline_px) = style.outline_px {
            next.overlay.outline_px = outline_px;
        }
        if let Some(fade_out_seconds) = style.fade_out_seconds {
            next.overlay.fade_out_seconds = fade_out_seconds;
        }

        self.persist_settings_async(next.clone()).await?;
        let dto = OverlayDisplayOptionsDto::from(&next.overlay);
        {
            let mut guard = self.settings.write().await;
            *guard = next;
        }
        Ok(dto)
    }

    /// Switches the active translation provider and/or language pair and persists sanitized settings.
    pub async fn switch_translation_provider(
        &self,
        config: TranslationProviderConfig,
        src_lang: Option<String>,
        tgt_lang: Option<String>,
    ) -> Result<AppRuntimeStateDto, String> {
        let _write_tx = self.settings_write_mutex.lock().await;
        let current = {
            let guard = self.settings.read().await;
            guard.clone()
        };
        let mut next = current.clone();

        if let Some(raw_src) = src_lang {
            let trimmed = raw_src.trim();
            if !trimmed.is_empty() {
                next.src_lang = LanguageCode::new(trimmed.to_owned())
                    .map_err(|err| format!("invalid source language '{trimmed}': {err}"))?;
            }
        }
        if let Some(raw_tgt) = tgt_lang {
            let trimmed = raw_tgt.trim();
            if !trimmed.is_empty() {
                next.tgt_lang = LanguageCode::new(trimmed.to_owned())
                    .map_err(|err| format!("invalid target language '{trimmed}': {err}"))?;
            }
        }

        // A credential is bound to the host it was entered for: switching providers or pointing
        // the OpenAI-compatible provider at another origin drops the stored key so it can never
        // be sent to the new host.
        let effective_config = config;
        next.translation_provider = effective_config.clone();
        // Refuse an unsavable change before any side effect (secret deletion, hot swap).
        self.ensure_can_save(&next)?;
        for secret_ref in
            effective_config.secrets_invalidated_by_change_from(&current.translation_provider)
        {
            self.delete_secret(secret_ref)
                .await
                .map_err(|err| format!("failed to clear provider secret: {err}"))?;
        }

        let factory = self.translator_factory();
        let model_bin_path = match &effective_config {
            TranslationProviderConfig::LocalModel { model_id, .. } => {
                Some(self.models_root_dir.join(model_id).join("model.bin"))
            }
            _ => None,
        };
        let should_hot_swap = match &effective_config {
            TranslationProviderConfig::LocalModel { .. } => {
                if let Some(path) = model_bin_path {
                    spawn_blocking(move || path.is_file())
                        .await
                        .map_err(|err| format!("failed to check local model artifact: {err}"))?
                } else {
                    false
                }
            }
            TranslationProviderConfig::OpenAiCompatible {
                base_url, model, ..
            } => !base_url.trim().is_empty() && !model.trim().is_empty(),
            TranslationProviderConfig::DeepL { .. }
            | TranslationProviderConfig::GoogleCloud { .. }
            | TranslationProviderConfig::GasWebhook { .. } => effective_config
                .required_secret_refs()
                .iter()
                .all(|r| self.secret_store.is_configured(r)),
            TranslationProviderConfig::Mock { .. } => true,
        };

        let new_status = if should_hot_swap {
            self.translator_manager
                .switch_provider(effective_config.clone(), factory)
                .await
                .map_err(|err| format!("failed to switch translation provider: {err}"))?;
            TranslatorStatusDto::Ok
        } else {
            TranslatorStatusDto::error(describe_provider_unavailable(
                &effective_config,
                self.secret_store.as_ref(),
            ))
        };

        self.persist_settings_async(next.clone()).await?;

        {
            let mut glossary_mgr = self.glossary_manager.write().await;
            glossary_mgr.set_language_pair(next.src_lang.clone(), next.tgt_lang.clone());
        }
        *self.translator_status.write().await = new_status;
        {
            let mut guard = self.settings.write().await;
            *guard = next.clone();
        }
        // Wake the pipeline bridge so a changed language pair applies without a restart.
        self.language_pair_tx.send_if_modified(|pair| {
            let next_pair = (next.src_lang.clone(), next.tgt_lang.clone());
            if *pair == next_pair {
                false
            } else {
                *pair = next_pair;
                true
            }
        });

        Ok(self.snapshot().await)
    }

    /// Returns which provider secrets are stored (booleans only).
    pub async fn secret_status(&self) -> SecretStatusDto {
        let config = self.settings.read().await.translation_provider.clone();
        SecretStatusDto::from_store(self.secret_store.as_ref(), &config)
    }

    /// Stores a provider secret (write-only). `kind` must belong to the active provider; the
    /// value is never echoed back. Replacing the GAS endpoint also clears the GAS bearer token,
    /// and the active translator is rebuilt when the provider becomes usable.
    ///
    /// Values longer than [`ProviderSecretKind::max_len`] bytes are rejected. The
    /// OpenAI-compatible key is stored together with the origin of the active `base_url`
    /// (`translation.openai_compatible.api_key_origin`) and is only used for that origin.
    pub async fn set_provider_secret(
        &self,
        kind: ProviderSecretKind,
        value: String,
    ) -> Result<SecretStatusDto, String> {
        let trimmed = value.trim();
        if trimmed.len() > kind.max_len() {
            return Err(format!(
                "secret value is too long (at most {} bytes)",
                kind.max_len()
            ));
        }
        let secret = Secret::new(trimmed);
        if secret.is_blank() {
            return Err("secret value must not be empty (use clear to remove it)".to_owned());
        }
        let _write_tx = self.settings_write_mutex.lock().await;
        self.ensure_secret_changeable(kind)?;
        let config = self.settings.read().await.translation_provider.clone();
        if !kind.applies_to(&config) {
            return Err(
                "this secret does not belong to the active translation provider".to_owned(),
            );
        }

        // The key is bound to the origin it is entered for; without a reliable origin it could
        // never be used, so it is rejected up front.
        let key_origin = match (&kind, &config) {
            (
                ProviderSecretKind::OpenAiApiKey,
                TranslationProviderConfig::OpenAiCompatible { base_url, .. },
            ) => Some(url_origin(base_url).ok_or_else(|| {
                "set a valid base URL before storing the API key (its origin cannot be determined)"
                    .to_owned()
            })?),
            _ => None,
        };

        let secret_ref = kind.secret_ref();
        let dependents = kind.dependent_refs_to_clear();
        let mut backup: Vec<(SecretRef, Option<Secret>)> = Vec::new();
        for r in std::iter::once(&secret_ref).chain(dependents.iter()) {
            backup.push((
                r.clone(),
                self.secret_store
                    .resolve_if_set(r)
                    .map_err(|err| format!("failed to read secret store: {err}"))?,
            ));
        }
        for dep in &dependents {
            self.delete_secret(dep.clone())
                .await
                .map_err(|err| format!("failed to clear dependent secret: {err}"))?;
        }
        let mut stored = self
            .set_secret(secret_ref, secret)
            .await
            .map_err(|err| format!("failed to store secret: {err}"));
        if let (Ok(()), Some(origin)) = (&stored, key_origin) {
            stored = self
                .set_secret(SecretRef::openai_api_key_origin(), Secret::new(origin))
                .await
                .map_err(|err| format!("failed to store secret: {err}"));
        }

        let result = match stored {
            Ok(()) => self.rebuild_active_provider(&config).await,
            Err(err) => Err(err),
        };
        if let Err(err) = result {
            // Roll back so an invalid value never replaces a working one.
            self.restore_secrets(backup).await;
            return Err(err);
        }
        Ok(self.secret_status().await)
    }

    /// Stores a secret off the async runtime: OS keychain calls can block (e.g. an unlock
    /// prompt), so they run on the blocking thread pool.
    async fn set_secret(&self, secret_ref: SecretRef, value: Secret) -> Result<(), CoreError> {
        let store = self.secret_store.clone();
        spawn_blocking(move || store.set(&secret_ref, value))
            .await
            .map_err(|_| secret_task_failed())?
    }

    /// Deletes a secret off the async runtime (see [`Self::set_secret`]).
    async fn delete_secret(&self, secret_ref: SecretRef) -> Result<(), CoreError> {
        let store = self.secret_store.clone();
        spawn_blocking(move || store.delete(&secret_ref))
            .await
            .map_err(|_| secret_task_failed())?
    }

    /// Writes back the previous values of a failed secret update without ever leaving a value
    /// paired with a dependent record that belongs to another value (fail closed).
    ///
    /// `backup[0]` is the updated secret, the rest are its dependents
    /// ([`ProviderSecretKind::dependent_refs_to_clear`], e.g. the OpenAI-compatible key's origin
    /// record or the GAS bearer token). The order is:
    ///
    /// 1. Clear the dependents. If that fails, stop: the new value and its new dependents stay
    ///    together, which is consistent.
    /// 2. Restore the updated secret. If that fails, stop: the new value stays without
    ///    dependents (for the OpenAI-compatible key: without origin, so it is never sent).
    /// 3. Restore the dependents. If one fails, delete the restored secret, so the old value is
    ///    never paired with a dependent written for the new one.
    ///
    /// Failures are logged with a fixed message (never the value or the key name).
    async fn restore_secrets(&self, backup: Vec<(SecretRef, Option<Secret>)>) {
        let mut entries = backup.into_iter();
        let Some((primary_ref, primary_old)) = entries.next() else {
            return;
        };
        let dependents: Vec<(SecretRef, Option<Secret>)> = entries.collect();

        for (dep_ref, _) in &dependents {
            if self.delete_secret(dep_ref.clone()).await.is_err() {
                warn_restore_failed();
                return;
            }
        }

        let restored = match primary_old {
            Some(value) => self.set_secret(primary_ref.clone(), value).await,
            None => self.delete_secret(primary_ref.clone()).await,
        };
        if restored.is_err() {
            warn_restore_failed();
            return;
        }

        for (dep_ref, old) in dependents {
            let Some(value) = old else {
                continue;
            };
            if self.set_secret(dep_ref, value).await.is_err() {
                warn_restore_failed();
                if self.delete_secret(primary_ref).await.is_err() {
                    warn_restore_failed();
                }
                return;
            }
        }
    }

    /// Deletes a provider secret (idempotent).
    pub async fn clear_provider_secret(
        &self,
        kind: ProviderSecretKind,
    ) -> Result<SecretStatusDto, String> {
        let _write_tx = self.settings_write_mutex.lock().await;
        self.ensure_secret_changeable(kind)?;
        self.delete_secret(kind.secret_ref())
            .await
            .map_err(|err| format!("failed to clear secret: {err}"))?;
        for dep in kind.dependent_refs_to_clear() {
            self.delete_secret(dep)
                .await
                .map_err(|err| format!("failed to clear dependent secret: {err}"))?;
        }
        Ok(self.secret_status().await)
    }

    async fn rebuild_active_provider(
        &self,
        config: &TranslationProviderConfig,
    ) -> Result<(), String> {
        let ready = config
            .required_secret_refs()
            .iter()
            .all(|r| self.secret_store.is_configured(r));
        if !ready || matches!(config, TranslationProviderConfig::LocalModel { .. }) {
            return Ok(());
        }
        self.translator_manager
            .switch_provider(config.clone(), self.translator_factory())
            .await
            .map_err(|err| format!("failed to switch translation provider: {err}"))?;
        *self.translator_status.write().await = TranslatorStatusDto::Ok;
        Ok(())
    }

    /// Updates glossary selection, `hotwords_score`, and optional custom glossary directory.
    pub async fn update_glossary_settings(
        &self,
        enabled_profiles: Vec<String>,
        hotwords_score: f32,
        glossary_dir: Option<String>,
    ) -> Result<GlossarySettingsStateDto, String> {
        let clamped_score = if hotwords_score.is_finite() {
            (hotwords_score.clamp(0.5, 3.0) * 10.0).round() / 10.0
        } else {
            1.5
        };

        let _write_tx = self.settings_write_mutex.lock().await;
        let mut next = {
            let guard = self.settings.read().await;
            guard.clone()
        };

        next.glossary.enabled_profiles.clone_from(&enabled_profiles);
        next.hotwords_score = clamped_score;
        if let Some(dir) = glossary_dir {
            next.glossary.glossary_dir = normalize_optional_dir(Some(dir.as_str()));
        } else {
            next.glossary.glossary_dir =
                normalize_optional_dir(next.glossary.glossary_dir.as_deref());
        }
        self.ensure_can_save(&next)?;

        let target_dir = next
            .glossary
            .glossary_dir
            .as_deref()
            .map_or_else(|| self.default_glossary_dir.clone(), PathBuf::from);
        let default_dir_for_blocking = self.default_glossary_dir.clone();
        let next_glossary_for_blocking = next.glossary.clone();
        let src_lang = next.src_lang.clone();
        let tgt_lang = next.tgt_lang.clone();

        let disk_load = spawn_blocking(move || {
            reload_glossary_on_blocking(
                &target_dir,
                &default_dir_for_blocking,
                &next_glossary_for_blocking,
                src_lang,
                tgt_lang,
                clamped_score,
            )
        })
        .await
        .map_err(|err| format!("glossary reload task failed: {err}"))??;

        if disk_load.is_none() {
            let mut glossary_mgr = self.glossary_manager.write().await;
            glossary_mgr
                .set_hotwords_score(clamped_score)
                .map_err(|err| format!("invalid hotwords_score: {err}"))?;
        }

        self.persist_settings_async(next.clone()).await?;

        if let Some(ReloadedGlossary {
            manager: reloaded_mgr,
            file_paths: updated_paths,
        }) = disk_load
        {
            {
                let mut glossary_mgr = self.glossary_manager.write().await;
                *glossary_mgr = reloaded_mgr;
            }
            {
                let mut file_paths = self.glossary_file_paths.write().await;
                *file_paths = updated_paths;
            }
        } else {
            let mut glossary_mgr = self.glossary_manager.write().await;
            glossary_mgr
                .set_hotwords_score(clamped_score)
                .map_err(|err| format!("invalid hotwords_score: {err}"))?;
            glossary_mgr.set_enabled_profiles(enabled_profiles);
        }

        {
            let mut guard = self.settings.write().await;
            *guard = next.clone();
        }

        Ok(self.glossary_snapshot(&next).await)
    }

    /// Marks the first-run setup wizard as completed and persists sanitized settings.
    pub async fn complete_first_run_wizard(&self) -> Result<AppRuntimeStateDto, String> {
        let _write_tx = self.settings_write_mutex.lock().await;
        let mut next = {
            let guard = self.settings.read().await;
            guard.clone()
        };
        next.first_run_completed = true;
        self.persist_settings_async(next.clone()).await?;
        {
            let mut guard = self.settings.write().await;
            *guard = next;
        }

        Ok(self.snapshot().await)
    }

    /// Saves a custom Mumble plugin directory override when provided and updates detected paths.
    pub async fn record_custom_mumble_dir(&self, custom_dir: Option<&str>) -> Result<(), String> {
        let trimmed = custom_dir
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let dir_for_detect = trimmed.clone();
        let detected = spawn_blocking(move || detect_mumble_environment(dir_for_detect.as_deref()))
            .await
            .map_err(|err| format!("failed to detect Mumble plugin directories: {err}"))?;

        {
            let mut paths = self.detected_mumble_paths.write().await;
            *paths = detected.paths;
        }
        {
            let mut flatpak = self.is_flatpak_mumble.write().await;
            *flatpak = detected.is_flatpak;
        }

        if let Some(dir) = trimmed {
            let _write_tx = self.settings_write_mutex.lock().await;
            let mut next = {
                let guard = self.settings.read().await;
                guard.clone()
            };
            next.custom_mumble_plugin_dir = Some(dir);
            self.persist_settings_async(next.clone()).await?;
            let mut guard = self.settings.write().await;
            *guard = next;
        }
        Ok(())
    }

    /// Returns the detected Mumble paths and Flatpak detection state.
    pub async fn detected_mumble_info(&self) -> (Vec<String>, bool) {
        let paths = self.detected_mumble_paths.read().await.clone();
        let is_flatpak = *self.is_flatpak_mumble.read().await;
        (paths, is_flatpak)
    }

    /// Inserts or updates a subtitle entry in the bounded in-memory ring buffer.
    pub async fn record_subtitle(&self, entry: SubtitleEntry) {
        let mut guard = self.subtitles.lock().await;
        if let Some(existing) = guard
            .iter_mut()
            .find(|item| item.utterance_id == entry.utterance_id)
        {
            *existing = entry;
            return;
        }
        if guard.len() >= MAX_RECENT_SUBTITLES {
            guard.pop_front();
        }
        guard.push_back(entry);
    }

    /// Clears stored subtitles matching `source`.
    pub async fn clear_subtitles_for_source(&self, source: &str) {
        let mut guard = self.subtitles.lock().await;
        guard.retain(|item| item.speaker_key.source != source);
    }

    /// Replaces the current [`ConnectionStatusDto`] snapshot.
    pub async fn set_connection_status(&self, status: ConnectionStatusDto) {
        *self.connection_status.write().await = status;
    }

    /// Returns a clone of the current [`ConnectionStatusDto`] snapshot.
    pub async fn connection_status(&self) -> ConnectionStatusDto {
        self.connection_status.read().await.clone()
    }

    /// Looks up a [`ModelProfile`] by ID from the built-in catalog.
    #[must_use]
    pub fn find_model_profile(&self, model_id: &str) -> Option<ModelProfile> {
        default_model_catalog()
            .into_iter()
            .find(|profile| profile.model_id == model_id)
    }

    /// Returns a clone of the current persisted settings (they contain no secrets).
    pub async fn sanitized_settings(&self) -> AppSettings {
        self.settings.read().await.clone()
    }

    /// Returns the path where `kotoha-settings.json` is stored.
    #[must_use]
    pub fn settings_path(&self) -> &Path {
        self.settings_store.path()
    }

    /// Returns the source language currently configured in settings.
    pub async fn current_language_pair(&self) -> (LanguageCode, LanguageCode) {
        let guard = self.settings.read().await;
        (guard.src_lang.clone(), guard.tgt_lang.clone())
    }

    async fn glossary_snapshot(&self, settings: &AppSettings) -> GlossarySettingsStateDto {
        let mgr = self.glossary_manager.read().await;
        let file_paths = self.glossary_file_paths.read().await;
        let enabled_vec = mgr.enabled_profiles().to_vec();
        let enabled_set: HashSet<&str> = enabled_vec.iter().map(String::as_str).collect();

        let profiles = mgr
            .profiles()
            .iter()
            .map(|profile| {
                let id = glossary_profile_id(profile);
                // Enabled selection is still name-based; the legacy slug(name) id is accepted too.
                let enabled = enabled_set.contains(profile.name.as_str())
                    || enabled_set.contains(id.as_str())
                    || enabled_set.contains(slugify_profile_id(&profile.name).as_str());
                let file_path = file_paths.get(&glossary_path_key(profile)).cloned();
                GlossaryProfileSummaryDto {
                    id,
                    name: profile.name.clone(),
                    src_lang: profile.src_lang.as_str().to_owned(),
                    tgt_lang: profile.tgt_lang.as_str().to_owned(),
                    term_count: profile.terms.len(),
                    enabled,
                    file_path,
                }
            })
            .collect();
        drop(file_paths);
        drop(mgr);

        let glossary_dir = normalize_optional_dir(settings.glossary.glossary_dir.as_deref())
            .or_else(|| Some(self.default_glossary_dir.display().to_string()));

        GlossarySettingsStateDto {
            profiles,
            enabled_profiles: enabled_vec,
            hotwords_score: settings.hotwords_score,
            glossary_dir,
        }
    }

    /// Checks that `next` may be saved. Mutating methods call this before any side effect, so a
    /// refused change leaves secrets, the translator and the in-memory settings untouched.
    fn ensure_can_save(&self, next: &AppSettings) -> Result<(), String> {
        if self.settings_save_blocked {
            return Err(
                "settings cannot be saved in this session because the existing settings file \
                 must be kept unchanged (see the notice in the settings window); resolve it and \
                 restart Kotoha"
                    .to_owned(),
            );
        }
        self.settings_store
            .ensure_preserves_legacy_secrets(next)
            .map_err(|_| LEGACY_SECRETS_LOCKED_MESSAGE.to_owned())
    }

    /// Refuses to set or clear `kind` while its only durable copy is a legacy plaintext field
    /// kept in the settings file (the file's value would win again after a restart).
    fn ensure_secret_changeable(&self, kind: ProviderSecretKind) -> Result<(), String> {
        if self.settings_store.retains_legacy_secret(kind) {
            return Err(LEGACY_SECRETS_LOCKED_MESSAGE.to_owned());
        }
        Ok(())
    }

    async fn persist_settings_async(&self, settings: AppSettings) -> Result<(), String> {
        self.ensure_can_save(&settings)?;
        let store = self.settings_store.clone();
        spawn_blocking(move || {
            store
                .save(&settings)
                .map_err(|err| format!("failed to persist settings: {err}"))
        })
        .await
        .map_err(|err| format!("settings persistence task failed: {err}"))?
    }
}

/// Validates a user-supplied Mumble plugin directory (absolute, existing, a directory).
///
/// Returns the canonical path (symlinks resolved). Symlinked directories are accepted
/// deliberately, since Mumble setups commonly symlink the plugin folder; the resolved target is
/// what gets written to and persisted, so a later change of the link cannot redirect the install.
pub fn validate_custom_plugin_dir(raw: &str) -> Result<PathBuf, String> {
    let path = PathBuf::from(raw.trim());
    if !path.is_absolute() {
        return Err("The plugin directory must be an absolute path.".to_owned());
    }
    let canonical = fs::canonicalize(&path).map_err(|_| {
        "The specified plugin directory does not exist or is not accessible.".to_owned()
    })?;
    if !canonical.is_dir() {
        return Err("The specified plugin path is not a directory.".to_owned());
    }
    Ok(canonical)
}

/// Returns a user-safe reason (never secret values) why `config` could not be activated.
fn describe_provider_unavailable(
    config: &TranslationProviderConfig,
    secrets: &dyn SecretStore,
) -> String {
    let missing_secret = config
        .required_secret_refs()
        .iter()
        .any(|r| !secrets.is_configured(r));
    let detail = if missing_secret {
        "the required API key / endpoint is not set (saved keys are lost when the app restarts)"
    } else if matches!(config, TranslationProviderConfig::LocalModel { .. }) {
        "the local translation model is not downloaded or could not be loaded"
    } else {
        "the provider could not be initialized; check its settings"
    };
    format!("The configured translation provider is not active because {detail}. Placeholder translations are shown instead.")
}

/// Converts [`PluginInstallOutcome`] + detected environment into [`PluginInstallResultDto`].
#[must_use]
pub fn map_plugin_install_outcome(
    outcome: &PluginInstallOutcome,
    platform: HostOsPlatform,
    detected_paths: Vec<String>,
    is_flatpak_hint: bool,
) -> PluginInstallResultDto {
    let target_dir = outcome
        .path()
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .map_or_else(
            || {
                let raw = outcome.path().to_string_lossy();
                match raw.rsplit_once(['/', '\\']) {
                    Some((dir, _)) => dir.to_owned(),
                    None => raw.into_owned(),
                }
            },
            |p| p.display().to_string(),
        );
    let is_flatpak = is_flatpak_hint || target_dir.contains("info.mumble.Mumble");
    let flatpak_hint = is_flatpak.then(|| {
        "Flatpak Mumble detected: grant runtime IPC socket access via \
         flatpak override --user --filesystem=xdg-run/kotoha_v1.sock info.mumble.Mumble"
            .to_owned()
    });

    match outcome {
        PluginInstallOutcome::Installed {
            path,
            replaced_existing,
            ..
        } => {
            let verb = if *replaced_existing {
                "Updated"
            } else {
                "Installed"
            };
            PluginInstallResultDto {
                status: PluginInstallStatus::Installed,
                platform,
                target_path: target_dir,
                detected_paths,
                is_flatpak,
                flatpak_hint,
                message: format!("{verb} Kotoha Mumble plugin at {}.", path.display()),
            }
        }
        PluginInstallOutcome::AlreadyUpToDate { path, .. } => PluginInstallResultDto {
            status: PluginInstallStatus::AlreadyUpToDate,
            platform,
            target_path: target_dir,
            detected_paths,
            is_flatpak,
            flatpak_hint,
            message: format!("Mumble plugin is already up to date at {}.", path.display()),
        },
        PluginInstallOutcome::LockedByRunningApp { guidance, .. } => PluginInstallResultDto {
            status: PluginInstallStatus::LockedByRunningApp,
            platform,
            target_path: target_dir,
            detected_paths,
            is_flatpak,
            flatpak_hint,
            message: guidance.clone(),
        },
    }
}

/// Resolves Mumble plugin bytes from embedded compile-time payload or local build artifact fallback.
pub fn resolve_mumble_plugin_bytes() -> Result<Vec<u8>, String> {
    if let Some(embedded) = embedded_mumble_plugin_bytes() {
        return Ok(embedded.to_vec());
    }

    let filename = plugin_filename().map_err(|err| err.to_string())?;
    let mut candidates = Vec::new();
    if let Ok(explicit_path) = std::env::var("KOTOHA_MUMBLE_PLUGIN_PATH") {
        let trimmed = explicit_path.trim();
        if !trimmed.is_empty() {
            candidates.push(PathBuf::from(trimmed));
        }
    }

    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    if let Some(repo_root) = manifest_dir.parent().and_then(Path::parent) {
        candidates.push(repo_root.join("plugins/build/mumble").join(filename));
        candidates.push(
            repo_root
                .join("plugins/build/mumble/Release")
                .join(filename),
        );
        candidates.push(repo_root.join("plugins/build/mumble/Debug").join(filename));
    }

    if let Ok(cwd) = std::env::current_dir() {
        candidates.push(cwd.join("plugins/build/mumble").join(filename));
        candidates.push(cwd.join("plugins/build/mumble/Release").join(filename));
    }

    if let Ok(exe) = std::env::current_exe() {
        if let Some(exe_dir) = exe.parent() {
            candidates.push(exe_dir.join(filename));
            candidates.push(exe_dir.join("resources").join(filename));
        }
    }

    for candidate in &candidates {
        if candidate.is_file() {
            let bytes = fs::read(candidate).map_err(|err| {
                format!(
                    "failed to read Mumble plugin binary at '{}': {err}",
                    candidate.display()
                )
            })?;
            if !bytes.is_empty() {
                return Ok(bytes);
            }
        }
    }

    Err(format!(
        "Mumble plugin binary ({filename}) is not embedded and was not found in local build paths"
    ))
}

/// Detects Mumble plugin directories across Windows, macOS, and Linux (including Flatpak).
#[must_use]
pub fn detect_mumble_environment(custom_dir: Option<&str>) -> DetectedMumblePaths {
    let custom_path = custom_dir
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);
    let candidates = discover_mumble_plugin_dirs(custom_path.as_deref()).unwrap_or_default();
    let is_flatpak = candidates
        .iter()
        .any(|c| c.kind == MumblePluginDirKind::LinuxFlatpak && c.detected_on_disk);
    let paths = candidates
        .into_iter()
        .map(|c| c.path.display().to_string())
        .collect();
    DetectedMumblePaths { paths, is_flatpak }
}

/// Resolves the default application data directory (`kotoha`) for persistent settings, models, and
/// glossaries.
#[must_use]
pub fn resolve_app_data_dir() -> PathBuf {
    if let Some(override_dir) = std::env::var_os("KOTOHA_DATA_DIR") {
        let p = PathBuf::from(override_dir);
        if !p.as_os_str().is_empty() {
            return p;
        }
    }

    #[cfg(target_os = "windows")]
    if let Some(app_data) = std::env::var_os("APPDATA") {
        if !app_data.is_empty() {
            return PathBuf::from(app_data).join("Kotoha");
        }
    }

    #[cfg(target_os = "macos")]
    if let Some(home) = std::env::var_os("HOME") {
        if !home.is_empty() {
            return PathBuf::from(home).join("Library/Application Support/Kotoha");
        }
    }

    if let Some(xdg_config) = std::env::var_os("XDG_CONFIG_HOME") {
        if !xdg_config.is_empty() {
            return PathBuf::from(xdg_config).join("kotoha");
        }
    }

    if let Some(home) = std::env::var_os("HOME") {
        if !home.is_empty() {
            return PathBuf::from(home).join(".config/kotoha");
        }
    }

    PathBuf::from(".kotoha")
}

fn warn_restore_failed() {
    eprintln!(
        "warning: failed to restore a previous provider secret after a failed update; please \
         re-enter it"
    );
}

fn secret_task_failed() -> CoreError {
    CoreError::SecretStore("secret store task failed".to_owned())
}

/// The app's [`TranslatorFactory`]: local models through [`LocalNmtTranslatorFactory`], every
/// other provider through an [`HttpTranslatorFactory`] whose secrets are an
/// [`OriginBoundSecrets`] view built for the very config passed to [`TranslatorFactory::create`].
///
/// The origin check therefore always runs against the config the translator is built for, never
/// against a config captured earlier (a factory built for one `base_url` cannot hand the key to
/// another).
struct OriginBoundTranslatorFactory {
    local_factory: LocalNmtTranslatorFactory,
    secrets: Arc<dyn SecretStore>,
}

impl TranslatorFactory for OriginBoundTranslatorFactory {
    fn create(&self, config: &TranslationProviderConfig) -> Result<Arc<dyn Translator>, CoreError> {
        match config {
            TranslationProviderConfig::LocalModel { .. } => self.local_factory.create(config),
            TranslationProviderConfig::OpenAiCompatible { .. }
            | TranslationProviderConfig::DeepL { .. }
            | TranslationProviderConfig::GoogleCloud { .. }
            | TranslationProviderConfig::GasWebhook { .. }
            | TranslationProviderConfig::Mock { .. } => {
                let view = OriginBoundSecrets::new(self.secrets.clone(), config);
                HttpTranslatorFactory::with_secret_store(Arc::new(view)).create(config)
            }
        }
    }
}

fn build_translator_factory(
    models_root_dir: &Path,
    secrets: Arc<dyn SecretStore>,
) -> OriginBoundTranslatorFactory {
    OriginBoundTranslatorFactory {
        local_factory: LocalNmtTranslatorFactory::new(models_root_dir),
        secrets,
    }
}

fn resolve_default_glossary_dir(data_root: &Path) -> PathBuf {
    let data_glossaries = data_root.join("glossaries");
    if data_glossaries.is_dir() {
        return data_glossaries;
    }

    if let Ok(cwd) = std::env::current_dir() {
        let cwd_glossaries = cwd.join("glossaries");
        if cwd_glossaries.is_dir() {
            return cwd_glossaries;
        }
    }

    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    if let Some(repo_root) = manifest_dir.parent().and_then(Path::parent) {
        let repo_glossaries = repo_root.join("glossaries");
        if repo_glossaries.is_dir() {
            return repo_glossaries;
        }
    }

    data_glossaries
}

struct ReloadedGlossary {
    manager: GlossaryManager,
    file_paths: GlossaryFilePaths,
}

fn reload_glossary_on_blocking(
    target_dir: &Path,
    default_dir: &Path,
    glossary_settings: &GlossarySettings,
    src_lang: LanguageCode,
    tgt_lang: LanguageCode,
    hotwords_score: f32,
) -> Result<Option<ReloadedGlossary>, String> {
    if !target_dir.is_dir() {
        return Ok(None);
    }
    let repo = TomlGlossaryRepository::new();
    let mut manager =
        GlossaryManager::from_settings(&repo, default_dir, glossary_settings, src_lang, tgt_lang)
            .map_err(|err| format!("failed to apply glossary settings: {err}"))?;
    manager
        .set_hotwords_score(hotwords_score)
        .map_err(|err| format!("invalid hotwords_score: {err}"))?;
    let file_paths = scan_glossary_file_paths(target_dir);
    Ok(Some(ReloadedGlossary {
        manager,
        file_paths,
    }))
}

fn normalize_optional_dir(raw: Option<&str>) -> Option<String> {
    raw.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

fn load_glossary_manager(
    settings: &AppSettings,
    default_glossary_dir: &Path,
) -> Result<(GlossaryManager, GlossaryFilePaths), String> {
    let repo = TomlGlossaryRepository::new();
    let mut normalized_glossary_settings = settings.glossary.clone();
    normalized_glossary_settings.glossary_dir =
        normalize_optional_dir(settings.glossary.glossary_dir.as_deref());

    let target_dir = normalized_glossary_settings
        .glossary_dir
        .as_deref()
        .map_or(default_glossary_dir, Path::new);

    let mut mgr = if target_dir.is_dir() {
        let has_explicit_selection = !normalized_glossary_settings.enabled_profiles.is_empty()
            || settings.first_run_completed
            || normalized_glossary_settings.glossary_dir.is_some();

        if has_explicit_selection {
            GlossaryManager::from_settings(
                &repo,
                default_glossary_dir,
                &normalized_glossary_settings,
                settings.src_lang.clone(),
                settings.tgt_lang.clone(),
            )
            .map_err(|err| {
                format!(
                    "failed to load glossaries from '{}': {err}",
                    target_dir.display()
                )
            })?
        } else {
            GlossaryManager::from_dir(
                &repo,
                target_dir,
                settings.src_lang.clone(),
                settings.tgt_lang.clone(),
            )
            .map_err(|err| {
                format!(
                    "failed to load glossaries from '{}': {err}",
                    target_dir.display()
                )
            })?
        }
    } else {
        GlossaryManager::from_profiles(
            settings.src_lang.clone(),
            settings.tgt_lang.clone(),
            Vec::<GlossaryProfile>::new(),
        )
    };

    mgr.set_hotwords_score(settings.hotwords_score)
        .map_err(|err| format!("invalid hotwords_score in settings: {err}"))?;

    let file_paths = if target_dir.is_dir() {
        scan_glossary_file_paths(target_dir)
    } else {
        HashMap::new()
    };

    Ok((mgr, file_paths))
}

/// Glossary file paths keyed by (name, `src_lang`, `tgt_lang`), matching profile uniqueness.
type GlossaryFilePaths = HashMap<(String, String, String), String>;

fn glossary_path_key(profile: &GlossaryProfile) -> (String, String, String) {
    (
        profile.name.clone(),
        profile.src_lang.as_str().to_owned(),
        profile.tgt_lang.as_str().to_owned(),
    )
}

/// UI id of a profile: slug of the name plus the language pair, so same-name profiles of
/// different pairs stay distinct.
fn glossary_profile_id(profile: &GlossaryProfile) -> String {
    format!(
        "{}-{}-{}",
        slugify_profile_id(&profile.name),
        profile.src_lang.as_str(),
        profile.tgt_lang.as_str()
    )
}

fn scan_glossary_file_paths(dir: &Path) -> GlossaryFilePaths {
    let repo = TomlGlossaryRepository::new();
    let mut map = HashMap::new();
    let Ok(entries) = fs::read_dir(dir) else {
        return map;
    };

    for entry in entries.flatten() {
        let path = entry.path();
        let is_toml = path.is_file()
            && path
                .extension()
                .and_then(|ext| ext.to_str())
                .is_some_and(|ext| ext.eq_ignore_ascii_case("toml"));
        if !is_toml {
            continue;
        }
        if let Ok(profile) = repo.load_file(&path) {
            map.insert(glossary_path_key(&profile), path.display().to_string());
        }
    }
    map
}

fn fnv1a_64_hex(input: &str) -> String {
    const FNV_OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
    const FNV_PRIME: u64 = 0x0100_0000_01b3;

    let mut hash = FNV_OFFSET_BASIS;
    for byte in input.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(FNV_PRIME);
    }
    format!("{hash:016x}")
}

fn slugify_profile_id(name: &str) -> String {
    let trimmed_input = name.trim();
    let mut out = String::with_capacity(trimmed_input.len());
    let mut last_dash = false;
    let mut has_non_ascii_alnum = false;

    for ch in trimmed_input.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            last_dash = false;
        } else {
            if !ch.is_ascii_whitespace() && ch != '-' && ch != '_' {
                has_non_ascii_alnum = true;
            }
            if !last_dash && !out.is_empty() {
                out.push('-');
                last_dash = true;
            }
        }
    }

    let trimmed = out.trim_end_matches('-');
    if trimmed.is_empty() {
        format!("profile-{}", fnv1a_64_hex(trimmed_input))
    } else if has_non_ascii_alnum {
        format!("{trimmed}-{}", fnv1a_64_hex(trimmed_input))
    } else {
        trimmed.to_owned()
    }
}
