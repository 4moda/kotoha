//! TypeScript bindings for the Tauri command / event DTOs (see `kotoha_core::ts_bindings`).
//!
//! The complete binding set (app DTOs plus every core type) is checked against
//! `app/ui/src/types/generated/` by `tests/ts_bindings_test.rs`; rerun it with
//! `KOTOHA_UPDATE_TS_BINDINGS=1` to regenerate the files.

use kotoha_core::ts_bindings::{core_bindings, BindingSet};

use crate::state::{
    AppRuntimeStateDto, DownloadProgressEventDto, OverlayStyleUpdateInput, PluginInstallResultDto,
};

/// Every type the UI consumes over the Tauri boundary: the full snapshot (which pulls in the
/// connection, overlay, glossary, secret-status and catalog types), command results, events, and
/// command inputs.
#[must_use]
pub fn app_bindings() -> BindingSet {
    core_bindings()
        .with::<AppRuntimeStateDto>()
        .with::<DownloadProgressEventDto>()
        .with::<PluginInstallResultDto>()
        .with::<OverlayStyleUpdateInput>()
}
