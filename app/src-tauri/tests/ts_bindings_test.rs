//! Checks that `app/ui/src/types/generated/` matches the Rust DTOs (`src/ts_bindings.rs`).
//!
//! Regenerate with:
//! `KOTOHA_UPDATE_TS_BINDINGS=1 cargo test --manifest-path app/src-tauri/Cargo.toml --test ts_bindings_test`

#![allow(clippy::expect_used)]

use std::path::PathBuf;

use kotoha_app_lib::ts_bindings::app_bindings;
use kotoha_core::ts_bindings::check_or_update_bindings;

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

#[test]
fn checked_in_bindings_match_rust_types_exactly() {
    let diff =
        check_or_update_bindings(&app_bindings(), &repo_root(), true).expect("render bindings");
    assert!(
        diff.is_clean(),
        "generated TS bindings are stale; rerun with KOTOHA_UPDATE_TS_BINDINGS=1: {diff:?}"
    );
}

#[test]
fn app_bindings_keep_ui_type_names_and_optional_fields() {
    let rendered = app_bindings().render().expect("render bindings");
    for name in [
        "AppRuntimeState.ts",
        "ConnectionStatus.ts",
        "OverlayDisplayOptions.ts",
        "OverlayStyleUpdateInput.ts",
        "GlossarySettingsState.ts",
        "GlossaryProfileSummary.ts",
        "PluginInstallResult.ts",
        "DownloadProgressEvent.ts",
        "SecretStatus.ts",
        "TranslatorStatus.ts",
        "HostOsPlatform.ts",
        "ModelProfile.ts",
    ] {
        assert!(
            rendered.contains_key(name),
            "missing generated binding file"
        );
    }
    assert!(!rendered.keys().any(|k| k.ends_with("Dto.ts")));
    assert!(rendered["AppRuntimeState.ts"].contains("model_catalog: Array<ModelProfile>"));
    assert!(rendered["DownloadProgressEvent.ts"].contains("error_message?: string"));
    assert!(rendered["PluginInstallResult.ts"].contains("flatpak_hint?: string"));
    assert!(rendered["OverlayStyleUpdateInput.ts"].contains("max_lines?: number"));
}
