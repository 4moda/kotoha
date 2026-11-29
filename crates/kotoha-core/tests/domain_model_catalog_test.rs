//! Unit tests for the model catalog manifest (`src/domain/model_catalog.rs`).

#![allow(clippy::expect_used, clippy::unwrap_used)]

use kotoha_core::domain::{
    builtin_model_catalog, default_model_catalog, validate_model_file_path, ComputeDevice,
    CoreError, LicenseCaution, ModelBackend, ModelCatalogManifest, ModelFile, ModelProfile,
    BUILTIN_MODEL_CATALOG_JSON, MODEL_CATALOG_SCHEMA_VERSION, PENDING_RELEASE_MANIFEST_SHA256,
};

const REAL_SHA: &str = "9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08";

fn sample_profile() -> ModelProfile {
    ModelProfile {
        model_id: "sample-int8".to_owned(),
        display_name: "Sample".to_owned(),
        backend: ModelBackend::CTranslate2,
        supported_langs: vec!["en->ja".to_owned()],
        recommended_device: ComputeDevice::Cpu,
        supported_devices: vec![ComputeDevice::Auto, ComputeDevice::Cpu],
        compute_type: "int8".to_owned(),
        size_mb: 1,
        license: "MIT".to_owned(),
        license_caution: LicenseCaution::CommercialOk,
        summary: "Sample model".to_owned(),
        files: vec![ModelFile {
            path: "model.bin".to_owned(),
            url: "https://example.com/model.bin".to_owned(),
            size_bytes: Some(4),
            sha256: REAL_SHA.to_owned(),
        }],
    }
}

fn manifest_with(profile: ModelProfile) -> ModelCatalogManifest {
    ModelCatalogManifest {
        schema_version: MODEL_CATALOG_SCHEMA_VERSION,
        models: vec![profile],
    }
}

#[allow(clippy::needless_pass_by_value)]
fn assert_invalid(result: Result<(), CoreError>) {
    assert!(
        matches!(result, Err(CoreError::InvalidModelCatalog(_))),
        "expected InvalidModelCatalog"
    );
}

#[test]
fn builtin_manifest_parses_and_lists_design_profiles() {
    let manifest = builtin_model_catalog().expect("embedded manifest must be valid");
    assert_eq!(manifest.schema_version, MODEL_CATALOG_SCHEMA_VERSION);
    let ids: Vec<&str> = manifest
        .models
        .iter()
        .map(|m| m.model_id.as_str())
        .collect();
    assert_eq!(
        ids,
        vec![
            "fugumt-en-ja-int8",
            "opus-mt-en-ja-int8",
            "nllb-200-distilled-600m-int8",
            "nllb-200-1.3b-fp16",
        ]
    );
    assert_eq!(default_model_catalog(), manifest.models);
    for model in &manifest.models {
        assert!(model.files.iter().any(|f| f.path == "model.bin"));
        assert!(model.supported_devices.contains(&model.recommended_device));
    }
    let nc: Vec<&str> = manifest
        .models
        .iter()
        .filter(|m| m.license_caution == LicenseCaution::NonCommercial)
        .map(|m| m.model_id.as_str())
        .collect();
    assert_eq!(
        nc,
        vec!["nllb-200-distilled-600m-int8", "nllb-200-1.3b-fp16"]
    );
}

/// Real hashes are pending owner action (#68). When they are filled in, this test flips and
/// must be updated together with the manifest.
#[test]
fn builtin_manifest_hashes_are_still_pending_release() {
    let manifest = builtin_model_catalog().expect("embedded manifest must be valid");
    for model in &manifest.models {
        assert!(model.has_pending_hashes());
        assert_eq!(model.total_size_bytes(), None);
        for file in &model.files {
            assert_eq!(file.sha256, PENDING_RELEASE_MANIFEST_SHA256);
        }
    }
}

#[test]
fn manifest_round_trips_through_json() {
    let manifest = manifest_with(sample_profile());
    let json = serde_json::to_string(&manifest).unwrap();
    let parsed = ModelCatalogManifest::from_json(&json).expect("valid manifest");
    assert_eq!(parsed, manifest);
    let reparsed = ModelCatalogManifest::from_json(BUILTIN_MODEL_CATALOG_JSON).unwrap();
    let rejson = serde_json::to_string(&reparsed).unwrap();
    assert_eq!(ModelCatalogManifest::from_json(&rejson).unwrap(), reparsed);
}

#[test]
fn manifest_rejects_unknown_fields_and_schema_versions() {
    let mut value = serde_json::to_value(manifest_with(sample_profile())).unwrap();
    value["models"][0]["download_url"] = serde_json::json!("https://example.com");
    assert!(matches!(
        ModelCatalogManifest::from_json(&value.to_string()),
        Err(CoreError::InvalidModelCatalog(_))
    ));

    let mut future = manifest_with(sample_profile());
    future.schema_version = MODEL_CATALOG_SCHEMA_VERSION + 1;
    assert_invalid(future.validate());

    let empty = ModelCatalogManifest {
        schema_version: MODEL_CATALOG_SCHEMA_VERSION,
        models: Vec::new(),
    };
    assert_invalid(empty.validate());

    assert!(matches!(
        ModelCatalogManifest::from_json("not json"),
        Err(CoreError::InvalidModelCatalog(_))
    ));
}

#[test]
fn manifest_rejects_duplicate_model_ids_and_files() {
    let mut dup_models = manifest_with(sample_profile());
    dup_models.models.push(sample_profile());
    assert_invalid(dup_models.validate());

    let mut dup_files = sample_profile();
    dup_files.files.push(dup_files.files[0].clone());
    assert_invalid(dup_files.validate());
}

#[test]
fn profile_validation_enforces_required_metadata() {
    assert!(sample_profile().validate().is_ok());

    let mut p = sample_profile();
    p.model_id = "../escape".to_owned();
    assert_invalid(p.validate());

    let mut p = sample_profile();
    p.summary = "  ".to_owned();
    assert_invalid(p.validate());

    let mut p = sample_profile();
    p.supported_devices = vec![ComputeDevice::Cuda];
    assert_invalid(p.validate());

    let mut p = sample_profile();
    p.supported_langs.clear();
    assert_invalid(p.validate());

    let mut p = sample_profile();
    p.size_mb = 0;
    assert_invalid(p.validate());

    let mut p = sample_profile();
    p.files.clear();
    assert_invalid(p.validate());

    let mut p = sample_profile();
    p.files[0].path = "config.json".to_owned();
    assert_invalid(p.validate());
}

#[test]
fn file_validation_requires_real_digest_with_size_or_pending_placeholder() {
    let base = sample_profile().files[0].clone();
    assert!(base.validate().is_ok());
    assert!(!base.is_pending());

    let mut pending = base.clone();
    pending.sha256 = PENDING_RELEASE_MANIFEST_SHA256.to_owned();
    pending.size_bytes = None;
    assert!(pending.validate().is_ok());
    assert!(pending.is_pending());

    let mut no_size = base.clone();
    no_size.size_bytes = None;
    assert_invalid(no_size.validate());

    let mut zero = base.clone();
    zero.size_bytes = Some(0);
    assert_invalid(zero.validate());

    let mut upper = base.clone();
    upper.sha256 = REAL_SHA.to_uppercase();
    assert_invalid(upper.validate());

    let mut short = base.clone();
    short.sha256 = "abc".to_owned();
    assert_invalid(short.validate());

    let mut http = base;
    http.url = "http://example.com/model.bin".to_owned();
    assert_invalid(http.validate());
}

#[test]
fn file_paths_must_be_safe_relative_components() {
    for ok in [
        "model.bin",
        "tokenizer/vocab.json",
        "a/b/c/d.txt",
        "source.spm",
    ] {
        assert!(validate_model_file_path(ok).is_ok(), "safe path rejected");
    }
    for bad in [
        "",
        "/model.bin",
        "../model.bin",
        "a/../b",
        "./model.bin",
        "a//b",
        "a\\b",
        "C:model.bin",
        ".hidden",
        "a/b/c/d/e",
        "model bin",
        "model.bin/",
    ] {
        assert!(
            validate_model_file_path(bad).is_err(),
            "unsafe path accepted"
        );
    }
}

#[test]
fn profile_size_helpers() {
    let mut p = sample_profile();
    assert_eq!(p.total_size_bytes(), Some(4));
    assert_eq!(p.estimated_size_bytes(), 1024 * 1024);
    p.files.push(ModelFile {
        path: "config.json".to_owned(),
        url: "https://example.com/config.json".to_owned(),
        size_bytes: None,
        sha256: PENDING_RELEASE_MANIFEST_SHA256.to_owned(),
    });
    assert_eq!(p.total_size_bytes(), None);
    assert!(p.has_pending_hashes());
}
