//! Unit tests for `kotoha-setup` settings persistence (`src/settings_store.rs`).

#![allow(clippy::expect_used, clippy::unwrap_used, clippy::too_many_lines)]

mod common;

use std::fs;

use common::unique_temp_dir;
use kotoha_core::domain::{
    CoreError, GlossarySettings, LanguageCode, ProviderSecretKind, Secret, SecretRef, SecretStore,
    SecretWriter, TranslationProviderConfig, MAX_SECRET_KEY_LEN,
};
use kotoha_core::infrastructure::InMemorySecretStore;
use kotoha_setup::{
    AppSettings, FileSettingsStore, OverlayFontFamily, OverlayStyleSettings, SetupError,
    DEFAULT_OVERLAY_FONT_WEIGHT, DEFAULT_OVERLAY_LINE_HEIGHT, DEFAULT_OVERLAY_OUTLINE_PX,
    SETTINGS_FILENAME,
};

fn settings_with(provider: TranslationProviderConfig) -> AppSettings {
    AppSettings {
        first_run_completed: true,
        src_lang: LanguageCode::new("en").unwrap(),
        tgt_lang: LanguageCode::new("ja").unwrap(),
        translation_provider: provider,
        glossary: GlossarySettings {
            enabled_profiles: vec!["eve".to_owned()],
            glossary_dir: Some("/tmp/glossaries".to_owned()),
        },
        hotwords_score: 1.75,
        overlay: OverlayStyleSettings {
            opacity: 0.9,
            font_size_px: 22,
            max_lines: 6,
            show_source_text: true,
            fade_out_seconds: 15,
            show_speaker_name: false,
            font_family: OverlayFontFamily::Serif,
            font_weight: 700,
            line_height: 1.6,
            outline_px: 3,
            locked: false,
            position_x: 120,
            position_y: 440,
            width: 820,
            height: 300,
        },
        custom_mumble_plugin_dir: Some("/opt/mumble/plugins".to_owned()),
    }
}

#[test]
fn settings_round_trip_as_is_and_file_contains_no_secret_values() {
    let root = unique_temp_dir("kotoha_settings_sec");
    let _ = fs::remove_dir_all(&root);
    let store = FileSettingsStore::in_dir(&root);
    assert_eq!(store.path(), root.join(SETTINGS_FILENAME));

    // The secret store holds a value for every kind; none may ever reach the settings file.
    let secrets = InMemorySecretStore::new()
        .with(
            &SecretRef::openai_api_key(),
            "sk-openai-super-secret-token-999",
        )
        .with(&SecretRef::deepl_api_key(), "deepl-secret-auth-key-xyz:fx")
        .with(
            &SecretRef::google_cloud_api_key(),
            "AIzaSyGoogleCloudSecretKey123",
        )
        .with(
            &SecretRef::gas_endpoint_url(),
            "https://script.google.com/macros/s/CAPABILITY-ID/exec",
        )
        .with(
            &SecretRef::gas_bearer_token(),
            "gas-webhook-bearer-secret-456",
        );

    let providers = [
        TranslationProviderConfig::OpenAiCompatible {
            base_url: "https://api.openai.com/v1".to_owned(),
            model: "gpt-4o-mini".to_owned(),
            timeout_ms: 15_000,
        },
        TranslationProviderConfig::DeepL {
            use_free_endpoint: true,
            timeout_ms: 10_000,
        },
        TranslationProviderConfig::GoogleCloud {
            project_id: Some("kotoha-gcp-proj".to_owned()),
            timeout_ms: 10_000,
        },
        TranslationProviderConfig::GasWebhook { timeout_ms: 12_000 },
    ];

    for provider in providers {
        let settings = settings_with(provider);
        store.save(&settings).expect("save should succeed");

        let raw_on_disk = fs::read_to_string(store.path()).expect("read settings JSON");
        for needle in [
            "sk-openai-super-secret",
            "deepl-secret-auth-key",
            "AIzaSyGoogle",
            "CAPABILITY-ID",
            "script.google.com",
            "gas-webhook-bearer",
            "api_key",
            "bearer_token",
            "endpoint_url",
        ] {
            assert!(
                !raw_on_disk.contains(needle),
                "'{needle}' leaked into kotoha-settings.json: {raw_on_disk}"
            );
        }

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(store.path()).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "settings file must have 0600 permissions");
        }

        // Settings serialize as-is and loading does not touch the secret store.
        assert_eq!(store.load(&secrets).expect("load"), settings);
    }
    for kind in ProviderSecretKind::ALL {
        assert!(secrets.is_configured(&kind.secret_ref()));
    }

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn legacy_settings_with_plaintext_secrets_are_migrated_into_the_secret_store() {
    let root = unique_temp_dir("kotoha_settings_legacy");
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).unwrap();
    let store = FileSettingsStore::in_dir(&root);

    let base = serde_json::to_value(settings_with(TranslationProviderConfig::Mock {
        prefix: "x".to_owned(),
    }))
    .unwrap();

    let legacy_providers = [
        (
            serde_json::json!({
                "type": "open_ai_compatible", "base_url": "https://api.openai.com/v1",
                "model": "gpt-4o-mini", "api_key": "sk-legacy-openai", "timeout_ms": 9000
            }),
            vec![(ProviderSecretKind::OpenAiApiKey, "sk-legacy-openai")],
            TranslationProviderConfig::OpenAiCompatible {
                base_url: "https://api.openai.com/v1".to_owned(),
                model: "gpt-4o-mini".to_owned(),
                timeout_ms: 9000,
            },
        ),
        (
            serde_json::json!({
                "type": "deep_l", "api_key": "legacy-deepl:fx",
                "use_free_endpoint": true, "timeout_ms": 8000
            }),
            vec![(ProviderSecretKind::DeepLApiKey, "legacy-deepl:fx")],
            TranslationProviderConfig::DeepL {
                use_free_endpoint: true,
                timeout_ms: 8000,
            },
        ),
        (
            serde_json::json!({
                "type": "google_cloud", "api_key": "__KOTOHA_SECRET_STORE__",
                "project_id": "p", "timeout_ms": 7000
            }),
            vec![],
            TranslationProviderConfig::GoogleCloud {
                project_id: Some("p".to_owned()),
                timeout_ms: 7000,
            },
        ),
        (
            serde_json::json!({
                "type": "gas_webhook",
                "endpoint_url": "https://script.google.com/macros/s/LEGACY-CAP/exec",
                "bearer_token": null, "timeout_ms": 6000
            }),
            vec![(
                ProviderSecretKind::GasEndpointUrl,
                "https://script.google.com/macros/s/LEGACY-CAP/exec",
            )],
            TranslationProviderConfig::GasWebhook { timeout_ms: 6000 },
        ),
    ];

    for (legacy_provider, expected_secrets, expected_config) in legacy_providers {
        let mut doc = base.clone();
        doc["translation_provider"] = legacy_provider;
        fs::write(store.path(), serde_json::to_string_pretty(&doc).unwrap()).unwrap();

        let secrets = InMemorySecretStore::new();
        let loaded = store.load(&secrets).expect("legacy file must load");
        assert_eq!(loaded.translation_provider, expected_config);

        // Plaintext values moved into the store (placeholders / null dropped).
        for kind in ProviderSecretKind::ALL {
            let expected = expected_secrets.iter().find(|(k, _)| *k == kind);
            match expected {
                Some((_, value)) => {
                    assert_eq!(
                        secrets.resolve(&kind.secret_ref()).unwrap().expose(),
                        *value
                    );
                }
                None => assert!(!secrets.is_configured(&kind.secret_ref()), "{kind:?}"),
            }
        }

        // File rewritten in the new shape: no plaintext, no legacy field names.
        let rewritten = fs::read_to_string(store.path()).unwrap();
        for needle in [
            "sk-legacy",
            "legacy-deepl",
            "LEGACY-CAP",
            "__KOTOHA_SECRET_STORE__",
            "api_key",
            "endpoint_url",
            "bearer_token",
        ] {
            assert!(!rewritten.contains(needle), "{needle} in {rewritten}");
        }
        // Idempotent: a second load changes nothing and does not need the secrets again.
        assert_eq!(store.load(&InMemorySecretStore::new()).unwrap(), loaded);
    }

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn settings_store_handles_missing_file_defaults_corrupt_json_and_validation() {
    let root = unique_temp_dir("kotoha_settings_err");
    let _ = fs::remove_dir_all(&root);
    let store = FileSettingsStore::in_dir(&root);
    let secrets = InMemorySecretStore::new();

    // 1. Missing settings file yields clean AppSettings::default()
    let default_loaded = store
        .load(&secrets)
        .expect("missing file should return defaults");
    assert_eq!(default_loaded, AppSettings::default());
    assert!(!default_loaded.first_run_completed);
    assert_eq!(default_loaded.src_lang.as_str(), "en");
    assert_eq!(default_loaded.tgt_lang.as_str(), "ja");
    assert!(default_loaded.overlay.locked);

    // 2. Corrupt JSON fails cleanly with SetupError::InvalidConfig
    fs::create_dir_all(&root).unwrap();
    fs::write(store.path(), "{not valid json!!!").unwrap();
    let corrupt_err = store
        .load(&secrets)
        .expect_err("corrupt JSON must fail cleanly");
    assert!(matches!(corrupt_err, SetupError::InvalidConfig(ref m) if m.contains("corrupted")));

    // 3. Invalid hotwords_score or overlay opacity fails validation before touching disk
    let mut bad_settings = AppSettings {
        hotwords_score: 0.0,
        ..AppSettings::default()
    };
    assert!(matches!(
        store.save(&bad_settings),
        Err(SetupError::InvalidConfig(_))
    ));

    bad_settings.hotwords_score = 1.5;
    bad_settings.overlay.opacity = f32::NAN;
    assert!(matches!(
        store.save(&bad_settings),
        Err(SetupError::InvalidConfig(_))
    ));

    bad_settings.overlay.opacity = 0.8;
    bad_settings.overlay.width = 0;
    assert!(matches!(
        store.save(&bad_settings),
        Err(SetupError::InvalidConfig(_))
    ));

    // 4. CoreError converts into SetupError without echoing secrets
    let converted: SetupError =
        CoreError::SecretMissing("translation.deepl.api_key".to_owned()).into();
    assert!(matches!(converted, SetupError::Core(_)));
    assert!(converted.to_string().contains("translation.deepl.api_key"));

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn load_or_recover_backs_up_corrupt_or_out_of_range_files_and_uses_defaults() {
    let root = unique_temp_dir("kotoha_settings_recover");
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).unwrap();
    let store = FileSettingsStore::in_dir(&root);
    let secrets = InMemorySecretStore::new();

    // Missing file: defaults, no notice.
    let outcome = store.load_or_recover(&secrets);
    assert_eq!(outcome.settings, AppSettings::default());
    assert!(outcome.notice.is_none());

    // Corrupt JSON is backed up and replaced by defaults with a notice.
    fs::write(store.path(), "{ not json").unwrap();
    let outcome = store.load_or_recover(&secrets);
    assert_eq!(outcome.settings, AppSettings::default());
    assert!(outcome.notice.is_some());
    assert!(!store.path().exists());
    let backups = || {
        fs::read_dir(&root)
            .unwrap()
            .flatten()
            .filter(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with("kotoha-settings.json.bak-")
            })
            .count()
    };
    assert_eq!(backups(), 1);

    // Out-of-range values (valid JSON) take the same path.
    let mut bad = serde_json::to_value(AppSettings::default()).unwrap();
    bad["overlay"]["font_size_px"] = serde_json::json!(500);
    fs::write(store.path(), bad.to_string()).unwrap();
    let outcome = store.load_or_recover(&secrets);
    assert_eq!(outcome.settings, AppSettings::default());
    assert!(!outcome.notice.unwrap().contains("500"));

    // A valid file still loads untouched.
    store.save(&AppSettings::default()).unwrap();
    assert!(store.load_or_recover(&secrets).notice.is_none());

    let _ = fs::remove_dir_all(&root);
}

fn backups_in(root: &std::path::Path) -> Vec<std::path::PathBuf> {
    let mut found: Vec<_> = fs::read_dir(root)
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("kotoha-settings.json.bak-")
        })
        .collect();
    found.sort();
    found
}

#[test]
fn unreadable_settings_file_is_left_untouched_and_saving_is_blocked() {
    let root = unique_temp_dir("kotoha_settings_unreadable");
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).unwrap();
    let store = FileSettingsStore::in_dir(&root);
    // A directory at the settings path makes the read fail with a non-NotFound I/O error.
    fs::create_dir_all(store.path()).unwrap();

    let outcome = store.load_or_recover(&InMemorySecretStore::new());
    assert_eq!(outcome.settings, AppSettings::default());
    assert!(outcome.save_blocked);
    assert!(outcome.notice.is_some());
    assert!(
        store.path().is_dir(),
        "the unreadable entry must not be renamed or removed"
    );
    assert!(backups_in(&root).is_empty());

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn recoveries_in_the_same_second_get_unique_backup_names() {
    let root = unique_temp_dir("kotoha_settings_unique_bak");
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).unwrap();
    let store = FileSettingsStore::in_dir(&root);
    let secrets = InMemorySecretStore::new();

    for round in 0..3 {
        fs::write(store.path(), format!("{{ broken {round}")).unwrap();
        let outcome = store.load_or_recover(&secrets);
        assert!(!outcome.save_blocked);
        assert!(outcome.notice.is_some());
    }
    let backups = backups_in(&root);
    assert_eq!(
        backups.len(),
        3,
        "no backup may overwrite another: {backups:?}"
    );

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn backups_never_contain_legacy_plaintext_secrets() {
    let root = unique_temp_dir("kotoha_settings_scrub");
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).unwrap();
    let store = FileSettingsStore::in_dir(&root);
    let secrets = InMemorySecretStore::new();

    // Legacy file with a plaintext key whose overlay values fail validation.
    let mut legacy = serde_json::to_value(AppSettings::default()).unwrap();
    legacy["translation_provider"] = serde_json::json!({
        "type": "deep_l",
        "api_key": "PLAINTEXT-LEGACY-KEY-1",
        "endpoint_url": "https://secret.example/hook",
    });
    legacy["overlay"]["font_size_px"] = serde_json::json!(500);
    fs::write(store.path(), legacy.to_string()).unwrap();
    let outcome = store.load_or_recover(&secrets);
    assert!(!outcome.save_blocked);

    // Not valid JSON, but a line still mentions the key.
    fs::write(
        store.path(),
        "{\n  \"api_key\": \"PLAINTEXT-LEGACY-KEY-2\",\n  oops\n",
    )
    .unwrap();
    let outcome = store.load_or_recover(&secrets);
    assert!(!outcome.save_blocked);

    // Not valid JSON: the value sits on the line after the key.
    fs::write(
        store.path(),
        "{\n  \"api_key\":\n    \"PLAINTEXT-LEGACY-KEY-3\",\n  oops\n",
    )
    .unwrap();
    let outcome = store.load_or_recover(&secrets);
    assert!(!outcome.save_blocked);

    // Not valid JSON: a hand-edited, unquoted key.
    fs::write(store.path(), "api_key: \"PLAINTEXT-LEGACY-KEY-4\"\n").unwrap();
    let outcome = store.load_or_recover(&secrets);
    assert!(!outcome.save_blocked);

    // Valid JSON, but `translation_provider` has an unexpected shape.
    let mut odd = serde_json::to_value(AppSettings::default()).unwrap();
    odd["translation_provider"] = serde_json::json!([{ "api_key": "PLAINTEXT-LEGACY-KEY-5" }]);
    fs::write(store.path(), odd.to_string()).unwrap();
    let outcome = store.load_or_recover(&secrets);
    assert!(!outcome.save_blocked);

    let backups = backups_in(&root);
    assert_eq!(backups.len(), 5);
    for backup in backups {
        let text = fs::read_to_string(&backup).unwrap();
        assert!(
            !text.contains("PLAINTEXT-LEGACY-KEY"),
            "a backup still contains a legacy plaintext key"
        );
        assert!(
            !text.contains("secret.example"),
            "a backup still contains the legacy endpoint URL"
        );
    }

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn migrated_openai_key_is_bound_to_the_legacy_base_url_origin() {
    let root = unique_temp_dir("kotoha_settings_legacy_origin");
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).unwrap();
    let store = FileSettingsStore::in_dir(&root);
    let mut doc = serde_json::to_value(AppSettings::default()).unwrap();

    doc["translation_provider"] = serde_json::json!({
        "type": "openai_compatible", "base_url": "https://API.example.com/v1",
        "model": "m", "api_key": "sk-legacy-bound", "timeout_ms": 1000
    });
    fs::write(store.path(), doc.to_string()).unwrap();
    let secrets = InMemorySecretStore::new();
    store.load(&secrets).expect("legacy file must load");
    assert!(secrets.is_configured(&SecretRef::openai_api_key()));
    assert_eq!(
        secrets
            .resolve(&SecretRef::openai_api_key_origin())
            .unwrap()
            .expose(),
        "https://api.example.com"
    );

    // An unparseable base URL records no origin, so the key is never usable (fail closed).
    doc["translation_provider"] = serde_json::json!({
        "type": "openai_compatible", "base_url": "https://a.example@b.example/v1",
        "model": "m", "api_key": "sk-legacy-unbound", "timeout_ms": 1000
    });
    fs::write(store.path(), doc.to_string()).unwrap();
    store.load(&secrets).expect("legacy file must load");
    assert!(!secrets.is_configured(&SecretRef::openai_api_key_origin()));

    let _ = fs::remove_dir_all(&root);
}

/// Secret writer whose writes always fail (e.g. an OS keychain that rejects the write).
#[derive(Debug, Default)]
struct FailingWriter;

impl SecretStore for FailingWriter {
    fn resolve(&self, secret_ref: &SecretRef) -> Result<Secret, CoreError> {
        Err(CoreError::SecretMissing(secret_ref.to_string()))
    }
}

impl SecretWriter for FailingWriter {
    fn set(&self, _: &SecretRef, _: Secret) -> Result<(), CoreError> {
        Err(CoreError::SecretStore("write failed".to_owned()))
    }

    fn delete(&self, _: &SecretRef) -> Result<(), CoreError> {
        Err(CoreError::SecretStore("delete failed".to_owned()))
    }
}

#[test]
fn failed_secret_migration_starts_with_defaults_and_asks_to_re_enter_keys() {
    let root = unique_temp_dir("kotoha_settings_migration_fail");
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).unwrap();
    let store = FileSettingsStore::in_dir(&root);
    let mut doc = serde_json::to_value(AppSettings::default()).unwrap();
    doc["translation_provider"] = serde_json::json!({
        "type": "deep_l", "api_key": "PLAINTEXT-MIGRATION-FAIL",
        "use_free_endpoint": true, "timeout_ms": 1000
    });
    fs::write(store.path(), doc.to_string()).unwrap();

    let outcome = store.load_or_recover(&FailingWriter);
    assert_eq!(outcome.settings, AppSettings::default());
    assert!(!outcome.save_blocked);
    let notice = outcome.notice.expect("a notice must ask to re-enter keys");
    assert!(notice.contains("re-enter"));
    assert!(!notice.contains("PLAINTEXT-MIGRATION-FAIL"));
    let backups = backups_in(&root);
    assert_eq!(backups.len(), 1);
    assert!(
        !fs::read_to_string(&backups[0])
            .unwrap()
            .contains("PLAINTEXT-MIGRATION-FAIL"),
        "the backup must not contain the legacy key"
    );

    let _ = fs::remove_dir_all(&root);
}

/// Memory-only writer that reports, like the app's keychain fallback, that it does not persist.
#[derive(Debug, Default)]
struct VolatileWriter(InMemorySecretStore);

impl SecretStore for VolatileWriter {
    fn resolve(&self, secret_ref: &SecretRef) -> Result<Secret, CoreError> {
        self.0.resolve(secret_ref)
    }
}

impl SecretWriter for VolatileWriter {
    fn set(&self, secret_ref: &SecretRef, value: Secret) -> Result<(), CoreError> {
        self.0.set(secret_ref, value)
    }

    fn delete(&self, secret_ref: &SecretRef) -> Result<(), CoreError> {
        self.0.delete(secret_ref)
    }

    fn persists_across_restarts(&self) -> bool {
        false
    }
}

/// `true` if the file at `path` still has exactly the bytes `original` (never prints them).
fn file_is_unchanged(path: &std::path::Path, original: &[u8]) -> bool {
    fs::read(path).is_ok_and(|now| now == original)
}

fn write_legacy(root: &std::path::Path, provider: serde_json::Value) -> FileSettingsStore {
    let _ = fs::remove_dir_all(root);
    fs::create_dir_all(root).unwrap();
    let store = FileSettingsStore::in_dir(root);
    let mut doc = serde_json::to_value(AppSettings::default()).unwrap();
    doc["translation_provider"] = provider;
    fs::write(store.path(), doc.to_string()).unwrap();
    store
}

#[test]
fn legacy_file_is_kept_when_the_secret_store_does_not_persist() {
    let root = unique_temp_dir("kotoha_settings_legacy_volatile");
    let store = write_legacy(
        &root,
        serde_json::json!({
            "type": "deep_l", "api_key": "PLAINTEXT-VOLATILE",
            "use_free_endpoint": true, "timeout_ms": 1000
        }),
    );
    let original = fs::read(store.path()).unwrap();

    let secrets = VolatileWriter::default();
    let outcome = store.load_or_recover(&secrets);
    // Usable for this session, but the file keeps the only durable copy.
    assert!(secrets.is_configured(&SecretRef::deepl_api_key()));
    assert!(matches!(
        outcome.settings.translation_provider,
        TranslationProviderConfig::DeepL { .. }
    ));
    assert!(!outcome.save_blocked, "saving stays possible");
    let notice = outcome.notice.expect("retention notice");
    assert!(!notice.contains("PLAINTEXT-VOLATILE"));
    assert!(
        file_is_unchanged(store.path(), &original),
        "the settings file must be left unchanged"
    );
    assert!(backups_in(&root).is_empty());

    // A save of the same provider writes the legacy field back verbatim.
    let mut changed = outcome.settings;
    changed.hotwords_score = 2.0;
    changed.translation_provider = TranslationProviderConfig::DeepL {
        use_free_endpoint: false,
        timeout_ms: 2000,
    };
    store
        .save(&changed)
        .expect("same provider type can be saved");
    let saved: serde_json::Value =
        serde_json::from_slice(&fs::read(store.path()).unwrap()).unwrap();
    assert!(
        saved["translation_provider"]["api_key"] == serde_json::json!("PLAINTEXT-VOLATILE"),
        "the legacy field must be kept verbatim"
    );
    assert!(
        (saved["hotwords_score"].as_f64().unwrap() - 2.0).abs() < f64::EPSILON,
        "other settings must be saved"
    );
    assert!(backups_in(&root).is_empty());

    // Another provider type would orphan the field: refused before writing.
    let after_save = fs::read(store.path()).unwrap();
    let mut other = changed;
    other.translation_provider = TranslationProviderConfig::GasWebhook { timeout_ms: 1000 };
    assert!(store.ensure_preserves_legacy_secrets(&other).is_err());
    let err = store
        .save(&other)
        .expect_err("another provider type is refused");
    assert!(err.to_string().contains("older version of Kotoha"));
    assert!(
        file_is_unchanged(store.path(), &after_save),
        "a refused save must not touch the file"
    );
    assert!(store.retains_legacy_secret(ProviderSecretKind::DeepLApiKey));
    assert!(!store.retains_legacy_secret(ProviderSecretKind::GasBearerToken));

    // Reloading with a persistent store migrates and lifts the restriction.
    let durable = InMemorySecretStore::new();
    let outcome = store.load_or_recover(&durable);
    assert!(!outcome.save_blocked);
    assert!(durable.is_configured(&SecretRef::deepl_api_key()));
    assert!(!fs::read_to_string(store.path())
        .unwrap()
        .contains("PLAINTEXT-VOLATILE"));
    store.save(&other).expect("no restriction after migration");

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn over_long_legacy_values_are_not_migrated_and_the_file_is_kept() {
    let root = unique_temp_dir("kotoha_settings_legacy_over_cap");
    let store = write_legacy(
        &root,
        serde_json::json!({
            "type": "gas_webhook",
            "endpoint_url": "https://script.google.com/macros/s/FITS/exec",
            "bearer_token": "T".repeat(MAX_SECRET_KEY_LEN + 1),
            "timeout_ms": 1000
        }),
    );
    let original = fs::read(store.path()).unwrap();

    let secrets = InMemorySecretStore::new();
    let outcome = store.load_or_recover(&secrets);
    // Nothing at all is migrated, not even the value that fits.
    for kind in ProviderSecretKind::ALL {
        assert!(!secrets.is_configured(&kind.secret_ref()));
    }
    assert!(outcome.save_blocked);
    let notice = outcome.notice.expect("over-long notice");
    assert!(
        !notice.contains("TTTT"),
        "the notice must not echo the value"
    );
    assert!(
        file_is_unchanged(store.path(), &original),
        "the settings file must be left unchanged"
    );
    assert!(backups_in(&root).is_empty());

    // Exactly the cap is migrated and the file rewritten.
    let store = write_legacy(
        &root,
        serde_json::json!({
            "type": "gas_webhook",
            "endpoint_url": "https://script.google.com/macros/s/FITS/exec",
            "bearer_token": "T".repeat(MAX_SECRET_KEY_LEN),
            "timeout_ms": 1000
        }),
    );
    let outcome = store.load_or_recover(&secrets);
    assert!(!outcome.save_blocked);
    assert!(secrets.is_configured(&SecretRef::gas_bearer_token()));
    assert!(!fs::read_to_string(store.path()).unwrap().contains("TTTT"));

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn overlay_typography_and_fade_settings_are_validated() {
    let valid = |patch: fn(&mut OverlayStyleSettings)| {
        let mut overlay = OverlayStyleSettings::default();
        patch(&mut overlay);
        overlay.validate().is_ok()
    };

    assert!(valid(|_| {}));
    // Fully transparent background is allowed (the text outline keeps subtitles readable).
    assert!(valid(|o| o.opacity = 0.0));
    assert!(valid(|o| o.opacity = 1.0));
    assert!(!valid(|o| o.opacity = 1.01));
    assert!(!valid(|o| o.opacity = -0.1));

    assert!(valid(|o| o.font_weight = 100));
    assert!(valid(|o| o.font_weight = 900));
    assert!(!valid(|o| o.font_weight = 0));
    assert!(!valid(|o| o.font_weight = 1000));
    assert!(!valid(|o| o.font_weight = 650));

    assert!(valid(|o| o.line_height = 1.0));
    assert!(valid(|o| o.line_height = 2.5));
    assert!(!valid(|o| o.line_height = 0.9));
    assert!(!valid(|o| o.line_height = 2.6));
    assert!(!valid(|o| o.line_height = f32::NAN));
    assert!(!valid(|o| o.line_height = f32::INFINITY));

    assert!(valid(|o| o.outline_px = 0));
    assert!(valid(|o| o.outline_px = 6));
    assert!(!valid(|o| o.outline_px = 7));

    assert!(valid(|o| o.fade_out_seconds = 0));
    assert!(valid(|o| o.fade_out_seconds = 300));
    assert!(!valid(|o| o.fade_out_seconds = 301));

    assert!(valid(|o| o.max_lines = 1));
    assert!(valid(|o| o.max_lines = 20));
    assert!(!valid(|o| o.max_lines = 0));
    assert!(!valid(|o| o.max_lines = 21));
}

#[test]
fn overlay_settings_written_before_typography_options_load_with_defaults() {
    let root = unique_temp_dir("kotoha_settings_overlay_defaults");
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).unwrap();
    let store = FileSettingsStore::in_dir(&root);

    let mut older = serde_json::to_value(AppSettings::default()).unwrap();
    let overlay = older["overlay"].as_object_mut().unwrap();
    for key in [
        "show_speaker_name",
        "font_family",
        "font_weight",
        "line_height",
        "outline_px",
    ] {
        overlay.remove(key);
    }
    fs::write(store.path(), older.to_string()).unwrap();

    let loaded = store.load(&InMemorySecretStore::new()).unwrap();
    assert!(loaded.overlay.show_speaker_name);
    assert_eq!(loaded.overlay.font_family, OverlayFontFamily::SansSerif);
    assert_eq!(loaded.overlay.font_weight, DEFAULT_OVERLAY_FONT_WEIGHT);
    assert!((loaded.overlay.line_height - DEFAULT_OVERLAY_LINE_HEIGHT).abs() < f32::EPSILON);
    assert_eq!(loaded.overlay.outline_px, DEFAULT_OVERLAY_OUTLINE_PX);

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn overlay_font_family_uses_snake_case_presets_and_rejects_free_text() {
    let mut value = serde_json::to_value(AppSettings::default()).unwrap();
    assert_eq!(value["overlay"]["font_family"], "sans_serif");

    value["overlay"]["font_family"] = serde_json::json!("monospace");
    let parsed: AppSettings = serde_json::from_value(value.clone()).unwrap();
    assert_eq!(parsed.overlay.font_family, OverlayFontFamily::Monospace);

    value["overlay"]["font_family"] = serde_json::json!("Comic Sans; color: red");
    assert!(serde_json::from_value::<AppSettings>(value).is_err());
}
