//! Global keyboard shortcut for locking / unlocking the overlay.
//!
//! The overlay is click-through while locked, so it cannot host a lock button; the tray menu and
//! this shortcut are the ways to toggle it.

use std::sync::Arc;

use tauri::{AppHandle, Manager};
use tauri_plugin_global_shortcut::{GlobalShortcutExt, ShortcutState};

use crate::commands::toggle_overlay_lock;
use crate::state::AppState;

/// Accelerator that toggles the overlay lock (`Ctrl+Alt+L`, `Cmd+Option+L` on macOS).
pub const TOGGLE_LOCK_SHORTCUT: &str = "CommandOrControl+Alt+L";

/// Installs the global-shortcut plugin and registers [`TOGGLE_LOCK_SHORTCUT`].
///
/// A failed registration (the combination is taken by another app, or the platform has no
/// global shortcuts, e.g. some Wayland sessions) is only a warning: the tray menu still works.
pub fn setup_shortcuts(app: &AppHandle) {
    let plugin = tauri_plugin_global_shortcut::Builder::new()
        .with_handler(|app, _shortcut, event| {
            if event.state() != ShortcutState::Pressed {
                return;
            }
            let app_handle = app.clone();
            tauri::async_runtime::spawn(async move {
                let state = app_handle.state::<Arc<AppState>>().inner().clone();
                if toggle_overlay_lock(&app_handle, &state).await.is_err() {
                    eprintln!("warning: failed to toggle the overlay lock from the shortcut");
                }
            });
        })
        .build();
    if app.plugin(plugin).is_err() {
        eprintln!("warning: failed to initialize the global shortcut plugin");
        return;
    }
    if app
        .global_shortcut()
        .register(TOGGLE_LOCK_SHORTCUT)
        .is_err()
    {
        eprintln!("warning: failed to register the overlay lock shortcut");
    }
}
