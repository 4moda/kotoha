//! Auto-setup utilities for Kotoha: Mumble plugin installer, HTTPS/SHA-256 model downloader,
//! and persistent settings store.

pub mod error;
pub mod manifest_tool;
pub mod model_downloader;
pub mod plugin_installer;
pub mod settings_store;

pub use error::SetupError;
pub use manifest_tool::{hash_model_dir, render_manifest_entry, ManifestEntry};
pub use model_downloader::{
    cleanup_stale_part_files, part_path_for, DownloadPhase, DownloadProgress, DownloadedArtifact,
    DownloadedModel, ModelDownloader, ModelDownloaderConfig, DEFAULT_DOWNLOAD_CONNECT_TIMEOUT_SECS,
    DEFAULT_DOWNLOAD_READ_TIMEOUT_SECS, DEFAULT_MAX_DOWNLOAD_BYTES, DEFAULT_MAX_DOWNLOAD_REDIRECTS,
    DOWNLOAD_SIZE_MARGIN_PERCENT, PENDING_RELEASE_MANIFEST_SHA256,
};
pub use plugin_installer::{
    discover_mumble_plugin_dirs, discover_mumble_plugin_dirs_for,
    discover_mumble_plugin_dirs_with_custom, install_plugin, install_plugin_for_os,
    is_locked_file_io_error, locked_plugin_guidance, plugin_filename, plugin_filename_for,
    MumblePluginDirCandidate, MumblePluginDirKind, PluginInstallOutcome, TargetPlatform,
};
pub use settings_store::{
    AppSettings, FileSettingsStore, OverlayFontFamily, OverlayStyleSettings, SettingsLoadOutcome,
    DEFAULT_OVERLAY_FADE_OUT_SECONDS, DEFAULT_OVERLAY_FONT_SIZE_PX, DEFAULT_OVERLAY_FONT_WEIGHT,
    DEFAULT_OVERLAY_HEIGHT, DEFAULT_OVERLAY_LINE_HEIGHT, DEFAULT_OVERLAY_MAX_LINES,
    DEFAULT_OVERLAY_OPACITY, DEFAULT_OVERLAY_OUTLINE_PX, DEFAULT_OVERLAY_POSITION_X,
    DEFAULT_OVERLAY_POSITION_Y, DEFAULT_OVERLAY_WIDTH, LEGACY_SECRETS_LOCKED_MESSAGE,
    OVERLAY_FADE_OUT_SECONDS_RANGE, OVERLAY_FONT_WEIGHT_RANGE, OVERLAY_LINE_HEIGHT_RANGE,
    OVERLAY_OUTLINE_PX_RANGE, SETTINGS_FILENAME,
};
