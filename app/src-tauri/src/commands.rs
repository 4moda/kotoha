//! Tauri v2 IPC command handlers matching `app/ui/src/services/tauriBridge.ts` 1:1.

use std::path::PathBuf;
use std::sync::Arc;

use kotoha_core::domain::{ProviderSecretKind, TranslationProviderConfig};
use kotoha_setup::{install_plugin, ModelDownloader, PluginInstallOutcome, SetupError};
use tauri::{AppHandle, Emitter, LogicalPosition, LogicalSize, Manager, State};

use crate::bridge::emit_overlay_style_changed;
use crate::state::{
    map_plugin_install_outcome, overlay_window_height, resolve_mumble_plugin_bytes,
    validate_custom_plugin_dir, AppRuntimeStateDto, AppState, DownloadProgressEventDto,
    GlossarySettingsStateDto, HostOsPlatform, ModelDownloadStatus, OverlayDisplayOptionsDto,
    OverlayStyleUpdateInput, PluginInstallResultDto, PluginInstallStatus, SecretStatusDto,
    EVENT_DOWNLOAD_PROGRESS, EVENT_OVERLAY_LOCK_CHANGED,
};

/// Returns the complete runtime snapshot for the React UI.
#[tauri::command]
pub async fn get_app_state(state: State<'_, Arc<AppState>>) -> Result<AppRuntimeStateDto, String> {
    Ok(state.snapshot().await)
}

/// Sets click-through lock state on the `overlay` window, persists it, and emits
/// `kotoha://overlay-lock-changed`.
#[tauri::command]
pub async fn set_overlay_locked(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    locked: bool,
) -> Result<OverlayDisplayOptionsDto, String> {
    apply_overlay_lock(&app, state.inner(), locked).await
}

/// Shows or hides the `overlay` window and returns the new visibility boolean.
#[tauri::command]
pub async fn toggle_overlay_visible(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    visible: Option<bool>,
) -> Result<bool, String> {
    apply_overlay_visibility(&app, state.inner(), visible).await
}

/// Installs the Mumble plugin binary into the auto-detected or `customDir` directory.
#[tauri::command]
#[allow(clippy::too_many_lines)]
pub async fn install_mumble_plugin(
    state: State<'_, Arc<AppState>>,
    custom_dir: Option<String>,
) -> Result<PluginInstallResultDto, String> {
    let platform = HostOsPlatform::current();

    let trimmed_custom = custom_dir
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);

    // Without an override, refresh detection as before (nothing is persisted for `None`).
    if trimmed_custom.is_none() {
        state.record_custom_mumble_dir(None).await?;
    }
    let (detected_paths, is_flatpak) = state.detected_mumble_info().await;

    // A user-supplied directory must be absolute, already exist and be a directory; it is
    // canonicalized (symlinks resolved) and the canonical path is what gets installed into and
    // persisted. A bad path is never persisted.
    let custom_canonical = if let Some(raw) = trimmed_custom.clone() {
        match tokio::task::spawn_blocking(move || validate_custom_plugin_dir(&raw))
            .await
            .map_err(|err| format!("failed to check custom plugin directory: {err}"))?
        {
            Ok(path) => Some(path.display().to_string()),
            Err(message) => {
                return Ok(PluginInstallResultDto {
                    status: PluginInstallStatus::Error,
                    platform,
                    target_path: trimmed_custom.unwrap_or_default(),
                    detected_paths,
                    is_flatpak,
                    flatpak_hint: None,
                    message,
                });
            }
        }
    } else {
        None
    };

    let Some(target_dir_str) = custom_canonical
        .clone()
        .or_else(|| detected_paths.first().cloned())
    else {
        return Ok(PluginInstallResultDto {
            status: PluginInstallStatus::NotFound,
            platform,
            target_path: String::new(),
            detected_paths,
            is_flatpak,
            flatpak_hint: None,
            message: "No Mumble Plugins directory could be detected on this system.".to_owned(),
        });
    };

    let plugin_bytes = match resolve_mumble_plugin_bytes() {
        Ok(bytes) => bytes,
        Err(err) => {
            return Ok(PluginInstallResultDto {
                status: PluginInstallStatus::NotFound,
                platform,
                target_path: target_dir_str,
                detected_paths,
                is_flatpak,
                flatpak_hint: None,
                message: err,
            });
        }
    };

    let target_dir = PathBuf::from(&target_dir_str);
    let outcome = tokio::task::spawn_blocking(move || install_plugin(&target_dir, &plugin_bytes))
        .await
        .map_err(|err| format!("plugin installation task failed: {err}"))?;

    match outcome {
        Ok(result) => {
            let succeeded = matches!(
                result,
                PluginInstallOutcome::Installed { .. }
                    | PluginInstallOutcome::AlreadyUpToDate { .. }
            );
            let (detected_paths, is_flatpak) =
                if let (true, Some(canonical)) = (succeeded, custom_canonical.as_deref()) {
                    // Persist the (canonical) override only now that the install worked.
                    state.record_custom_mumble_dir(Some(canonical)).await?;
                    state.detected_mumble_info().await
                } else {
                    (detected_paths, is_flatpak)
                };
            Ok(map_plugin_install_outcome(
                &result,
                platform,
                detected_paths,
                is_flatpak,
            ))
        }
        Err(SetupError::InvalidConfig(msg)) => Ok(PluginInstallResultDto {
            status: PluginInstallStatus::Error,
            platform,
            target_path: target_dir_str,
            detected_paths,
            is_flatpak,
            flatpak_hint: None,
            message: msg,
        }),
        Err(err) => Ok(PluginInstallResultDto {
            status: PluginInstallStatus::Error,
            platform,
            target_path: target_dir_str,
            detected_paths,
            is_flatpak,
            flatpak_hint: None,
            message: err.to_string(),
        }),
    }
}

/// Downloads and verifies every manifest file of `modelId` from the catalog, streaming
/// `kotoha://download-progress` events. Catalog entries whose SHA-256 is still pending are
/// refused (fail-closed).
#[tauri::command]
pub async fn download_model_profile(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    model_id: String,
) -> Result<DownloadProgressEventDto, String> {
    let profile = state
        .find_model_profile(&model_id)
        .ok_or_else(|| format!("unknown model profile '{model_id}'"))?;

    let fallback_total_bytes = profile
        .total_size_bytes()
        .unwrap_or_else(|| profile.estimated_size_bytes());
    let models_root = state.models_root_dir().to_path_buf();

    let downloader = ModelDownloader::new();
    let app_for_progress = app.clone();
    let model_id_for_progress = profile.model_id.clone();

    let download_res = downloader
        .download_model(&profile, &models_root, move |progress| {
            let event =
                DownloadProgressEventDto::from_setup_progress(&progress, fallback_total_bytes);
            let _ = app_for_progress.emit(EVENT_DOWNLOAD_PROGRESS, &event);
        })
        .await;

    match download_res {
        Ok(model) => {
            let final_event = DownloadProgressEventDto {
                model_id: model_id_for_progress,
                bytes_downloaded: model.bytes_downloaded,
                total_bytes: model.bytes_downloaded.max(fallback_total_bytes),
                status: ModelDownloadStatus::Verified,
                sha256_verified: model.verified,
                error_message: None,
            };
            let _ = app.emit(EVENT_DOWNLOAD_PROGRESS, &final_event);
            Ok(final_event)
        }
        Err(err) => {
            let failed_event = DownloadProgressEventDto {
                model_id: model_id_for_progress,
                bytes_downloaded: 0,
                total_bytes: fallback_total_bytes,
                status: ModelDownloadStatus::Failed,
                sha256_verified: false,
                error_message: Some(err.to_string()),
            };
            let _ = app.emit(EVENT_DOWNLOAD_PROGRESS, &failed_event);
            Err(err.to_string())
        }
    }
}

/// Switches the active translation provider and optional source/target language pair.
#[tauri::command]
pub async fn switch_translation_provider(
    state: State<'_, Arc<AppState>>,
    config: TranslationProviderConfig,
    src_lang: Option<String>,
    tgt_lang: Option<String>,
) -> Result<AppRuntimeStateDto, String> {
    state
        .switch_translation_provider(config, src_lang, tgt_lang)
        .await
}

/// Stores a provider secret (API key / token / GAS URL). Write-only: the value is never returned.
#[tauri::command]
pub async fn set_provider_secret(
    state: State<'_, Arc<AppState>>,
    kind: ProviderSecretKind,
    value: String,
) -> Result<SecretStatusDto, String> {
    state.set_provider_secret(kind, value).await
}

/// Deletes a provider secret.
#[tauri::command]
pub async fn clear_provider_secret(
    state: State<'_, Arc<AppState>>,
    kind: ProviderSecretKind,
) -> Result<SecretStatusDto, String> {
    state.clear_provider_secret(kind).await
}

/// Returns which provider secrets are configured (booleans only).
#[tauri::command]
pub async fn secret_status(state: State<'_, Arc<AppState>>) -> Result<SecretStatusDto, String> {
    Ok(state.secret_status().await)
}

/// Updates enabled glossary profiles, `hotwords_score`, and optional custom glossary directory.
#[tauri::command]
pub async fn update_glossary_settings(
    state: State<'_, Arc<AppState>>,
    enabled_profiles: Vec<String>,
    hotwords_score: f32,
    glossary_dir: Option<String>,
) -> Result<GlossarySettingsStateDto, String> {
    state
        .update_glossary_settings(enabled_profiles, hotwords_score, glossary_dir)
        .await
}

/// Updates overlay styling preferences, applies click-through lock if included, and emits
/// `kotoha://overlay-style-changed` to all windows.
#[tauri::command]
pub async fn update_overlay_style(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    style: OverlayStyleUpdateInput,
) -> Result<OverlayDisplayOptionsDto, String> {
    let previous_locked = state.snapshot().await.overlay_options.locked;
    let updated = state.update_overlay_style(style).await?;
    if updated.locked != previous_locked {
        apply_window_ignore_cursor(&app, updated.locked)?;
        let _ = app.emit(EVENT_OVERLAY_LOCK_CHANGED, updated.locked);
    }
    if apply_overlay_window_height(&app, &updated).is_err() {
        eprintln!("warning: failed to resize the overlay window");
    }
    let _ = emit_overlay_style_changed(&app, &updated);
    Ok(updated)
}

/// Marks the first-run setup wizard as completed and returns the refreshed runtime state.
#[tauri::command]
pub async fn complete_first_run_wizard(
    state: State<'_, Arc<AppState>>,
) -> Result<AppRuntimeStateDto, String> {
    state.complete_first_run_wizard().await
}

/// Helper shared between the Tauri command and system tray menu for locking/unlocking the overlay.
pub async fn apply_overlay_lock(
    app: &AppHandle,
    state: &Arc<AppState>,
    locked: bool,
) -> Result<OverlayDisplayOptionsDto, String> {
    let updated = state.set_overlay_locked(locked).await?;
    apply_window_ignore_cursor(app, locked)?;
    let _ = app.emit(EVENT_OVERLAY_LOCK_CHANGED, locked);
    let _ = emit_overlay_style_changed(app, &updated);
    Ok(updated)
}

/// Flips the overlay lock (click-through) state. Shared by the tray menu and the global
/// shortcut, so the overlay itself never needs a button.
pub async fn toggle_overlay_lock(
    app: &AppHandle,
    state: &Arc<AppState>,
) -> Result<OverlayDisplayOptionsDto, String> {
    let next_locked = !state.snapshot().await.overlay_options.locked;
    apply_overlay_lock(app, state, next_locked).await
}

/// Helper shared between the Tauri command and system tray menu for toggling overlay visibility.
pub async fn apply_overlay_visibility(
    app: &AppHandle,
    state: &Arc<AppState>,
    visible: Option<bool>,
) -> Result<bool, String> {
    let next_visible = state.set_overlay_visible(visible).await;
    if let Some(overlay_window) = app.get_webview_window("overlay") {
        if next_visible {
            overlay_window
                .show()
                .map_err(|err| format!("failed to show overlay window: {err}"))?;
        } else {
            overlay_window
                .hide()
                .map_err(|err| format!("failed to hide overlay window: {err}"))?;
        }
    }
    Ok(next_visible)
}

/// Resizes the overlay window to fit the configured subtitle region
/// ([`overlay_window_height`]), keeping its bottom edge where it was. The width is unchanged.
pub fn apply_overlay_window_height(
    app: &AppHandle,
    options: &OverlayDisplayOptionsDto,
) -> Result<(), String> {
    let Some(window) = app.get_webview_window("overlay") else {
        return Ok(());
    };
    let failed = |_| "failed to resize the overlay window".to_owned();
    let scale = window.scale_factor().map_err(failed)?;
    let size = window
        .inner_size()
        .map_err(failed)?
        .to_logical::<f64>(scale);
    let target = overlay_window_height(options);
    if (size.height - target).abs() < 0.5 {
        return Ok(());
    }
    let position = window
        .outer_position()
        .map_err(failed)?
        .to_logical::<f64>(scale);
    window
        .set_size(LogicalSize::new(size.width, target))
        .map_err(failed)?;
    window
        .set_position(LogicalPosition::new(
            position.x,
            position.y + size.height - target,
        ))
        .map_err(failed)?;
    Ok(())
}

fn apply_window_ignore_cursor(app: &AppHandle, locked: bool) -> Result<(), String> {
    if let Some(overlay_window) = app.get_webview_window("overlay") {
        overlay_window
            .set_ignore_cursor_events(locked)
            .map_err(|err| format!("failed to set overlay click-through state: {err}"))?;
    }
    Ok(())
}
