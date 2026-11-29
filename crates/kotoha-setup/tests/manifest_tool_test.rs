//! Tests for the release manifest helper (`src/manifest_tool.rs`, `hash-model-files` binary).

#![allow(clippy::expect_used, clippy::unwrap_used)]

mod common;

use std::fs;
use std::process::Command;

use common::{sha256_hex, unique_temp_dir};
use kotoha_core::domain::{ModelCatalogManifest, MODEL_CATALOG_SCHEMA_VERSION};
use kotoha_setup::{hash_model_dir, render_manifest_entry, SetupError};

fn write_model_dir(prefix: &str) -> std::path::PathBuf {
    let dir = unique_temp_dir(prefix);
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join("tokenizer")).unwrap();
    fs::write(dir.join("model.bin"), b"weights").unwrap();
    fs::write(dir.join("config.json"), b"{}").unwrap();
    fs::write(dir.join("tokenizer/source.spm"), b"spm").unwrap();
    fs::write(dir.join(".DS_Store"), b"junk").unwrap();
    fs::write(dir.join("model.bin.1.1.part"), b"partial").unwrap();
    dir
}

#[test]
fn hash_model_dir_lists_sorted_files_with_sizes_digests_and_urls() {
    let dir = write_model_dir("kotoha_hash_dir");
    let entry = hash_model_dir(&dir, "https://example.com/models/fugu/").expect("hash dir");

    let paths: Vec<&str> = entry.files.iter().map(|f| f.path.as_str()).collect();
    assert_eq!(
        paths,
        vec!["config.json", "model.bin", "tokenizer/source.spm"]
    );
    let bin = &entry.files[1];
    assert_eq!(bin.size_bytes, Some(7));
    assert_eq!(bin.sha256, sha256_hex(b"weights"));
    assert_eq!(bin.url, "https://example.com/models/fugu/model.bin");
    assert_eq!(
        entry.files[2].url,
        "https://example.com/models/fugu/tokenizer/source.spm"
    );
    assert_eq!(entry.size_mb, 1);
    for file in &entry.files {
        assert!(
            file.validate().is_ok(),
            "hashed entry must pass manifest validation"
        );
    }

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn rendered_entry_drops_into_a_valid_manifest() {
    let dir = write_model_dir("kotoha_hash_render");
    let entry = hash_model_dir(&dir, "https://example.com/m").expect("hash dir");
    let json = render_manifest_entry(&entry).expect("render");
    assert!(json.ends_with('\n'));
    let fragment: serde_json::Value = serde_json::from_str(&json).unwrap();

    let mut manifest: serde_json::Value =
        serde_json::from_str(kotoha_core::domain::BUILTIN_MODEL_CATALOG_JSON).unwrap();
    manifest["models"][0]["files"] = fragment["files"].clone();
    manifest["models"][0]["size_mb"] = fragment["size_mb"].clone();
    let parsed = ModelCatalogManifest::from_json(&manifest.to_string()).expect("valid manifest");
    assert_eq!(parsed.schema_version, MODEL_CATALOG_SCHEMA_VERSION);
    assert!(!parsed.models[0].has_pending_hashes());

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn hash_model_dir_rejects_bad_inputs() {
    let dir = write_model_dir("kotoha_hash_bad");
    assert!(matches!(
        hash_model_dir(&dir, "http://example.com"),
        Err(SetupError::InvalidConfig(_))
    ));
    assert!(matches!(
        hash_model_dir(&dir.join("missing"), "https://example.com"),
        Err(SetupError::InvalidConfig(_))
    ));
    let empty = unique_temp_dir("kotoha_hash_empty");
    fs::create_dir_all(&empty).unwrap();
    assert!(matches!(
        hash_model_dir(&empty, "https://example.com"),
        Err(SetupError::InvalidConfig(_))
    ));
    fs::write(dir.join("bad name.txt"), b"x").unwrap();
    assert!(matches!(
        hash_model_dir(&dir, "https://example.com"),
        Err(SetupError::InvalidConfig(_))
    ));
    let _ = fs::remove_dir_all(&dir);
    let _ = fs::remove_dir_all(&empty);
}

#[test]
fn hash_model_files_binary_prints_manifest_fragment() {
    let dir = write_model_dir("kotoha_hash_bin");
    let bin = env!("CARGO_BIN_EXE_hash-model-files");
    let out = Command::new(bin)
        .arg(&dir)
        .args(["--base-url", "https://example.com/m"])
        .output()
        .expect("run hash-model-files");
    assert!(out.status.success());
    let value: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(value["files"].as_array().map(Vec::len), Some(3));

    let usage = Command::new(bin).output().expect("run without args");
    assert_eq!(usage.status.code(), Some(2));
    let _ = fs::remove_dir_all(&dir);
}
