//! Tests for `kotoha-core` TypeScript binding generation (`src/ts_bindings.rs`).
//!
//! Regenerate the checked-in files with:
//! `KOTOHA_UPDATE_TS_BINDINGS=1 cargo test -p kotoha-core --test ts_bindings_test`

#![allow(clippy::expect_used)]

use std::path::PathBuf;

use kotoha_core::ts_bindings::{
    check_or_update_bindings, core_bindings, diff_bindings, write_bindings,
};

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

#[test]
fn checked_in_core_bindings_are_up_to_date() {
    let diff = check_or_update_bindings(&core_bindings(), &repo_root(), false)
        .expect("render core bindings");
    assert!(
        diff.is_clean(),
        "generated TS bindings are stale; rerun with KOTOHA_UPDATE_TS_BINDINGS=1: {diff:?}"
    );
}

#[test]
fn core_bindings_cover_boundary_types_with_number_integers() {
    let rendered = core_bindings().render().expect("render core bindings");
    for name in [
        "SubtitleEntry.ts",
        "SubtitleStage.ts",
        "SpeakerKey.ts",
        "UtteranceId.ts",
        "TranslationProviderConfig.ts",
        "ComputeDevice.ts",
        "ModelBackend.ts",
        "ModelProfile.ts",
        "ModelFile.ts",
        "LicenseCaution.ts",
        "ModelCatalogManifest.ts",
        "ProviderSecretKind.ts",
    ] {
        assert!(
            rendered.contains_key(name),
            "missing generated binding file"
        );
    }
    let joined: String = rendered.values().cloned().collect();
    assert!(!joined.contains("bigint"), "u64 must be emitted as number");

    let subtitle = &rendered["SubtitleEntry.ts"];
    assert!(subtitle.contains("failure_reason?: string"));
    let backend = &rendered["ModelBackend.ts"];
    assert!(backend.contains("\"c_translate2\""));
    assert!(backend.contains("\"open_ai_compatible\""));
    let provider = &rendered["TranslationProviderConfig.ts"];
    assert!(provider.contains("\"type\": \"openai_compatible\""));
    assert!(provider.contains("\"type\": \"deepl\""));
}

#[test]
fn diff_detects_stale_missing_and_extra_files() {
    let rendered = core_bindings().render().expect("render core bindings");
    let dir = std::env::temp_dir().join(format!("kotoha-ts-diff-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);

    let missing = diff_bindings(&rendered, &dir, true).expect("diff missing dir");
    assert_eq!(missing.stale.len(), rendered.len());

    write_bindings(&rendered, &dir, true).expect("write bindings");
    assert!(diff_bindings(&rendered, &dir, true)
        .expect("diff")
        .is_clean());

    std::fs::write(dir.join("Stale.ts"), "export type Stale = number;\n").expect("write extra");
    std::fs::write(dir.join("SubtitleEntry.ts"), "// edited by hand\n").expect("edit file");
    let diff = diff_bindings(&rendered, &dir, true).expect("diff");
    assert_eq!(diff.stale, vec!["SubtitleEntry.ts".to_owned()]);
    assert_eq!(diff.extra, vec!["Stale.ts".to_owned()]);
    assert!(diff_bindings(&rendered, &dir, false)
        .expect("diff subset")
        .extra
        .is_empty());

    std::fs::write(
        dir.join("SubtitleEntry.ts"),
        rendered["SubtitleEntry.ts"].replace('\n', "\r\n"),
    )
    .expect("write crlf");
    let crlf = diff_bindings(&rendered, &dir, false).expect("diff crlf");
    assert!(crlf.stale.is_empty(), "CRLF checkouts must compare equal");

    write_bindings(&rendered, &dir, true).expect("rewrite exact");
    assert!(!dir.join("Stale.ts").exists());
    let _ = std::fs::remove_dir_all(&dir);
}
