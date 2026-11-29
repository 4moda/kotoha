//! Tests for the keychain-backed secret store, its in-memory fallback, the origin binding of
//! the OpenAI-compatible key, the secret length caps and migration / rollback failure handling.
//!
//! Every test uses [`support::FakeKeychain`]; the real OS keychain is never touched.

#![allow(clippy::expect_used, clippy::unwrap_used, clippy::too_many_lines)]

mod support;

use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use kotoha_app_lib::secrets::{
    openai_key_origin_mismatch_notice, AppSecretStore, OriginBoundSecrets,
    OPENAI_KEY_UNRECOGNISED_BASE_URL_NOTICE, SECRETS_NOT_PERSISTED_NOTICE,
};
use kotoha_app_lib::state::AppState;
use kotoha_core::domain::{
    CoreError, ProviderSecretKind, Secret, SecretRef, SecretStore, SecretWriter,
    TranslationProviderConfig, MAX_SECRET_KEY_LEN, MAX_SECRET_URL_LEN,
};
use kotoha_setup::LEGACY_SECRETS_LOCKED_MESSAGE;
use support::{store_on, FakeKeychain};

const OPENAI_KEY: &str = "sk-keychain-test-never-leak";

fn unique_temp_dir(prefix: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    std::env::temp_dir().join(format!("{prefix}_{}_{}", std::process::id(), nanos))
}

fn openai_config(base_url: &str) -> TranslationProviderConfig {
    TranslationProviderConfig::OpenAiCompatible {
        base_url: base_url.to_owned(),
        model: "gpt-4o-mini".to_owned(),
        timeout_ms: 5_000,
    }
}

fn write_settings(data_dir: &std::path::Path, provider: &serde_json::Value) {
    fs::create_dir_all(data_dir).unwrap();
    let mut doc = serde_json::to_value(kotoha_setup::AppSettings::default()).unwrap();
    doc["translation_provider"] = provider.clone();
    fs::write(
        data_dir.join("kotoha-settings.json"),
        serde_json::to_string(&doc).unwrap(),
    )
    .unwrap();
}

#[test]
fn keychain_store_writes_through_and_reloads_known_entries() {
    let fake = FakeKeychain::new();
    let store = store_on(&fake);
    assert!(store.is_persistent());
    assert!(store.persistence_notice().is_none());

    store
        .set(&SecretRef::deepl_api_key(), Secret::new("deepl-key"))
        .unwrap();
    assert_eq!(
        fake.get_raw("translation.deepl.api_key").as_deref(),
        Some("deepl-key")
    );

    // A new store on the same keychain (an app restart) sees the value.
    let reopened = store_on(&fake);
    assert!(reopened.is_configured(&SecretRef::deepl_api_key()));
    reopened.delete(&SecretRef::deepl_api_key()).unwrap();
    reopened.delete(&SecretRef::deepl_api_key()).unwrap();
    assert!(fake.get_raw("translation.deepl.api_key").is_none());
    assert!(!reopened.is_configured(&SecretRef::deepl_api_key()));

    // Debug never prints values.
    store
        .set(
            &SecretRef::gas_bearer_token(),
            Secret::new("tok-debug-leak"),
        )
        .unwrap();
    assert!(
        !format!("{store:?}").contains("tok-debug-leak"),
        "Debug output of the store must be redacted"
    );
}

#[test]
fn unavailable_keychain_falls_back_to_memory_with_a_notice() {
    let store = AppSecretStore::open(FakeKeychain::unavailable());
    assert!(!store.is_persistent());
    assert_eq!(
        store.persistence_notice(),
        Some(SECRETS_NOT_PERSISTED_NOTICE)
    );
    store
        .set(&SecretRef::deepl_api_key(), Secret::new("in-memory"))
        .unwrap();
    assert!(store.is_configured(&SecretRef::deepl_api_key()));
}

#[test]
fn failed_keychain_write_leaves_the_cache_unchanged_and_error_is_fixed_text() {
    let fake = FakeKeychain::new();
    let store = store_on(&fake);
    fake.fail_writes_after(0);
    let err = store
        .set(
            &SecretRef::deepl_api_key(),
            Secret::new("value-not-in-error"),
        )
        .unwrap_err();
    assert!(matches!(err, CoreError::SecretStore(_)));
    assert!(
        !err.to_string().contains("value-not-in-error"),
        "keychain errors must not contain the value"
    );
    assert!(!store.is_configured(&SecretRef::deepl_api_key()));
}

#[test]
fn origin_bound_view_hides_a_key_stored_for_another_origin() {
    let inner = Arc::new(AppSecretStore::in_memory());
    inner
        .set(&SecretRef::openai_api_key(), Secret::new(OPENAI_KEY))
        .unwrap();
    inner
        .set(
            &SecretRef::openai_api_key_origin(),
            Secret::new("https://api.openai.com"),
        )
        .unwrap();
    inner
        .set(&SecretRef::deepl_api_key(), Secret::new("deepl"))
        .unwrap();

    let same = OriginBoundSecrets::new(inner.clone(), &openai_config("https://api.openai.com/v1"));
    assert_eq!(
        same.resolve(&SecretRef::openai_api_key()).unwrap().expose(),
        OPENAI_KEY
    );

    for other in [
        "https://evil.example/v1",
        "http://api.openai.com/v1",
        "https://api.openai.com:8443/v1",
    ] {
        let view = OriginBoundSecrets::new(inner.clone(), &openai_config(other));
        assert!(matches!(
            view.resolve(&SecretRef::openai_api_key()),
            Err(CoreError::SecretMissing(_))
        ));
        assert!(view
            .resolve_if_set(&SecretRef::openai_api_key())
            .unwrap()
            .is_none());
    }

    // Without an origin record the key is never handed out (fail closed).
    inner.delete(&SecretRef::openai_api_key_origin()).unwrap();
    let unbound = OriginBoundSecrets::new(inner, &openai_config("https://api.openai.com/v1"));
    assert!(!unbound.is_configured(&SecretRef::openai_api_key()));
    // Other secrets pass through.
    assert!(unbound.is_configured(&SecretRef::deepl_api_key()));
}

#[tokio::test]
async fn openai_key_is_stored_with_its_origin_and_mismatch_at_startup_is_reported() {
    let data_dir = unique_temp_dir("kotoha_secret_origin");
    let fake = FakeKeychain::new();
    let state = AppState::with_secret_store(&data_dir, store_on(&fake)).unwrap();
    state
        .switch_translation_provider(openai_config("https://api.openai.com/v1"), None, None)
        .await
        .unwrap();
    let status = state
        .set_provider_secret(ProviderSecretKind::OpenAiApiKey, OPENAI_KEY.to_owned())
        .await
        .unwrap();
    assert!(status.openai_api_key);
    assert_eq!(
        fake.get_raw("translation.openai_compatible.api_key_origin")
            .as_deref(),
        Some("https://api.openai.com")
    );
    drop(state);

    // Restart with the same base URL: the key is used again.
    let state = AppState::with_secret_store(&data_dir, store_on(&fake)).unwrap();
    let snap = state.snapshot().await;
    assert!(snap.secrets.openai_api_key);
    assert!(snap.settings_notice.is_none());
    drop(state);

    // The settings file is edited to point at another host while Kotoha is not running: the
    // key is not used and a non-secret notice is shown.
    write_settings(
        &data_dir,
        &serde_json::json!({
            "type": "openai_compatible", "base_url": "https://evil.example/v1",
            "model": "gpt-4o-mini", "timeout_ms": 5000
        }),
    );
    let state = AppState::with_secret_store(&data_dir, store_on(&fake)).unwrap();
    let snap = state.snapshot().await;
    assert!(!snap.secrets.openai_api_key);
    assert!(!state.secret_status().await.openai_api_key);
    let notice = snap.settings_notice.expect("origin mismatch notice");
    assert!(notice.contains(&openai_key_origin_mismatch_notice(
        "https://evil.example/v1"
    )));
    assert!(
        notice.contains("https://evil.example"),
        "the notice must name the current target host"
    );
    assert!(
        !notice.contains(OPENAI_KEY),
        "the notice must not contain the key"
    );
    let json = serde_json::to_string(&snap.provider).unwrap();
    assert!(!json.contains(OPENAI_KEY));

    // Re-entering the key binds it to the new origin.
    state
        .set_provider_secret(ProviderSecretKind::OpenAiApiKey, OPENAI_KEY.to_owned())
        .await
        .unwrap();
    assert_eq!(
        fake.get_raw("translation.openai_compatible.api_key_origin")
            .as_deref(),
        Some("https://evil.example")
    );
    assert!(state.snapshot().await.settings_notice.is_none());

    // Clearing the key also removes its origin record.
    state
        .clear_provider_secret(ProviderSecretKind::OpenAiApiKey)
        .await
        .unwrap();
    assert!(fake
        .get_raw("translation.openai_compatible.api_key")
        .is_none());
    assert!(fake
        .get_raw("translation.openai_compatible.api_key_origin")
        .is_none());

    let _ = fs::remove_dir_all(&data_dir);
}

#[tokio::test]
async fn switching_to_another_origin_deletes_the_key_and_its_origin_from_the_keychain() {
    let data_dir = unique_temp_dir("kotoha_secret_origin_switch");
    let fake = FakeKeychain::new();
    let state = AppState::with_secret_store(&data_dir, store_on(&fake)).unwrap();
    state
        .switch_translation_provider(openai_config("https://api.openai.com/v1"), None, None)
        .await
        .unwrap();
    state
        .set_provider_secret(ProviderSecretKind::OpenAiApiKey, OPENAI_KEY.to_owned())
        .await
        .unwrap();
    state
        .switch_translation_provider(openai_config("https://other.example/v1"), None, None)
        .await
        .unwrap();
    assert!(fake
        .get_raw("translation.openai_compatible.api_key")
        .is_none());
    assert!(fake
        .get_raw("translation.openai_compatible.api_key_origin")
        .is_none());

    let _ = fs::remove_dir_all(&data_dir);
}

#[tokio::test]
async fn unavailable_keychain_still_starts_and_reports_that_secrets_do_not_persist() {
    let data_dir = unique_temp_dir("kotoha_secret_fallback");
    let state =
        AppState::with_secret_store(&data_dir, AppSecretStore::open(FakeKeychain::unavailable()))
            .expect("startup must not depend on the keychain");
    assert!(!state.secrets_persistent());
    let notice = state
        .snapshot()
        .await
        .settings_notice
        .expect("not-persisted notice");
    assert!(notice.contains(SECRETS_NOT_PERSISTED_NOTICE));

    // Secrets still work for this session.
    state
        .switch_translation_provider(
            TranslationProviderConfig::DeepL {
                use_free_endpoint: true,
                timeout_ms: 5_000,
            },
            None,
            None,
        )
        .await
        .unwrap();
    let status = state
        .set_provider_secret(ProviderSecretKind::DeepLApiKey, "deepl-mem".to_owned())
        .await
        .unwrap();
    assert!(status.deepl_api_key);

    let _ = fs::remove_dir_all(&data_dir);
}

#[tokio::test]
async fn legacy_plaintext_keys_are_migrated_into_the_keychain_and_survive_restart() {
    let data_dir = unique_temp_dir("kotoha_secret_legacy");
    write_settings(
        &data_dir,
        &serde_json::json!({
            "type": "openai_compatible", "base_url": "https://api.openai.com/v1",
            "model": "gpt-4o-mini", "api_key": OPENAI_KEY, "timeout_ms": 5000
        }),
    );
    let fake = FakeKeychain::new();
    let state = AppState::with_secret_store(&data_dir, store_on(&fake)).unwrap();
    assert!(state.snapshot().await.secrets.openai_api_key);
    let rewritten = fs::read_to_string(state.settings_path()).unwrap();
    assert!(
        !rewritten.contains(OPENAI_KEY),
        "the rewritten settings file must not contain the legacy key"
    );
    assert_eq!(
        fake.get_raw("translation.openai_compatible.api_key")
            .as_deref(),
        Some(OPENAI_KEY)
    );
    drop(state);

    // Restart: the file no longer holds the key, the keychain does.
    let state = AppState::with_secret_store(&data_dir, store_on(&fake)).unwrap();
    let snap = state.snapshot().await;
    assert!(snap.secrets.openai_api_key);
    assert!(snap.settings_notice.is_none());

    let _ = fs::remove_dir_all(&data_dir);
}

#[tokio::test]
async fn failed_migration_starts_with_defaults_and_asks_to_re_enter_keys() {
    let data_dir = unique_temp_dir("kotoha_secret_migration_fail");
    write_settings(
        &data_dir,
        &serde_json::json!({
            "type": "deep_l", "api_key": "LEGACY-DEEPL-MIGRATION",
            "use_free_endpoint": true, "timeout_ms": 5000
        }),
    );
    let fake = FakeKeychain::new();
    fake.fail_writes_after(0);
    let state = AppState::with_secret_store(&data_dir, store_on(&fake))
        .expect("a failed migration must not abort startup");
    let snap = state.snapshot().await;
    assert_eq!(
        snap.provider,
        kotoha_setup::AppSettings::default().translation_provider
    );
    let notice = snap.settings_notice.expect("re-enter notice");
    assert!(notice.contains("re-enter"));
    assert!(!notice.contains("LEGACY-DEEPL-MIGRATION"));
    let leaked = fs::read_dir(&data_dir)
        .unwrap()
        .flatten()
        .filter(|e| e.path().is_file())
        .any(|e| {
            fs::read_to_string(e.path())
                .unwrap_or_default()
                .contains("LEGACY-DEEPL-MIGRATION")
        });
    assert!(!leaked, "no file may keep the legacy plaintext key");

    let _ = fs::remove_dir_all(&data_dir);
}

#[tokio::test]
async fn secret_values_over_the_length_cap_are_rejected_without_echoing_them() {
    let data_dir = unique_temp_dir("kotoha_secret_caps");
    let state = AppState::with_secret_store(&data_dir, store_on(&FakeKeychain::new())).unwrap();
    state
        .switch_translation_provider(
            TranslationProviderConfig::DeepL {
                use_free_endpoint: true,
                timeout_ms: 5_000,
            },
            None,
            None,
        )
        .await
        .unwrap();
    let too_long = "K".repeat(MAX_SECRET_KEY_LEN + 1);
    let err = state
        .set_provider_secret(ProviderSecretKind::DeepLApiKey, too_long)
        .await
        .expect_err("over-long key");
    assert!(err.contains("too long"));
    assert!(!err.contains("KKKK"), "the error must not echo the value");
    assert!(!state.secret_status().await.deepl_api_key);
    // Surrounding whitespace does not count; exactly the cap is accepted.
    let status = state
        .set_provider_secret(
            ProviderSecretKind::DeepLApiKey,
            format!("  {}  ", "K".repeat(MAX_SECRET_KEY_LEN)),
        )
        .await
        .unwrap();
    assert!(status.deepl_api_key);

    state
        .switch_translation_provider(
            TranslationProviderConfig::GasWebhook { timeout_ms: 5_000 },
            None,
            None,
        )
        .await
        .unwrap();
    let prefix = "https://script.google.com/macros/s/";
    let suffix = "/exec";
    let fit = format!(
        "{prefix}{}{suffix}",
        "A".repeat(MAX_SECRET_URL_LEN - prefix.len() - suffix.len())
    );
    assert_eq!(fit.len(), MAX_SECRET_URL_LEN);
    state
        .set_provider_secret(ProviderSecretKind::GasEndpointUrl, fit)
        .await
        .expect("a URL of exactly the cap is accepted");
    let over = format!(
        "{prefix}{}{suffix}",
        "B".repeat(MAX_SECRET_URL_LEN + 1 - prefix.len() - suffix.len())
    );
    let err = state
        .set_provider_secret(ProviderSecretKind::GasEndpointUrl, over)
        .await
        .expect_err("over-long URL");
    assert!(err.contains("too long"));
    assert!(
        !err.contains("script.google.com"),
        "the error must not echo the URL"
    );

    let _ = fs::remove_dir_all(&data_dir);
}

#[tokio::test]
async fn failed_rollback_is_reported_as_the_original_error_without_values() {
    let data_dir = unique_temp_dir("kotoha_secret_rollback");
    let fake = FakeKeychain::new();
    let state = AppState::with_secret_store(&data_dir, store_on(&fake)).unwrap();
    state
        .switch_translation_provider(
            TranslationProviderConfig::GasWebhook { timeout_ms: 5_000 },
            None,
            None,
        )
        .await
        .unwrap();
    state
        .set_provider_secret(
            ProviderSecretKind::GasEndpointUrl,
            "https://script.google.com/macros/s/CAP-OK/exec".to_owned(),
        )
        .await
        .unwrap();

    // Clearing the dependent token and storing the invalid URL succeed; the rollback writes fail.
    fake.fail_writes_after(2);
    let err = state
        .set_provider_secret(
            ProviderSecretKind::GasEndpointUrl,
            "ftp://script.google.com/macros/s/CAP-BAD/exec".to_owned(),
        )
        .await
        .expect_err("invalid scheme");
    assert!(
        !err.contains("CAP-BAD"),
        "the error must not contain the URL"
    );
    assert!(
        !err.contains("CAP-OK"),
        "the error must not contain the URL"
    );

    let _ = fs::remove_dir_all(&data_dir);
}

#[tokio::test]
async fn openai_key_cannot_be_stored_for_an_unparseable_base_url() {
    let data_dir = unique_temp_dir("kotoha_secret_unparseable");
    let state = AppState::with_secret_store(&data_dir, store_on(&FakeKeychain::new())).unwrap();
    state
        .switch_translation_provider(openai_config("https://my_host.example/v1"), None, None)
        .await
        .unwrap();
    let err = state
        .set_provider_secret(ProviderSecretKind::OpenAiApiKey, OPENAI_KEY.to_owned())
        .await
        .expect_err("no origin");
    assert!(err.contains("base URL"));
    assert!(!err.contains(OPENAI_KEY));
    assert!(!state.secret_status().await.openai_api_key);

    let _ = fs::remove_dir_all(&data_dir);
}

const KEY_REF: &str = "translation.openai_compatible.api_key";
const ORIGIN_REF: &str = "translation.openai_compatible.api_key_origin";
const GAS_ENDPOINT_REF: &str = "translation.gas_webhook.endpoint_url";
const GAS_TOKEN_REF: &str = "translation.gas_webhook.bearer_token";

/// `true` if any regular file in `dir` contains `needle`.
fn any_file_contains(dir: &std::path::Path, needle: &str) -> bool {
    fs::read_dir(dir)
        .unwrap()
        .flatten()
        .filter(|e| e.path().is_file())
        .any(|e| {
            fs::read_to_string(e.path())
                .unwrap_or_default()
                .contains(needle)
        })
}

/// `true` if the file at `path` still has exactly the bytes `original` (never prints them).
fn file_is_unchanged(path: &std::path::Path, original: &[u8]) -> bool {
    fs::read(path).is_ok_and(|now| now == original)
}

fn file_count(dir: &std::path::Path) -> usize {
    fs::read_dir(dir)
        .unwrap()
        .flatten()
        .filter(|e| e.path().is_file())
        .count()
}

/// The raw JSON value of `translation_provider.<name>` in the settings file (compared, never
/// printed).
fn provider_field(path: &std::path::Path, name: &str) -> Option<serde_json::Value> {
    let doc: serde_json::Value = serde_json::from_slice(&fs::read(path).ok()?).ok()?;
    doc.get("translation_provider")?.get(name).cloned()
}

#[tokio::test]
async fn legacy_keys_stay_in_the_file_when_the_keychain_is_unavailable() {
    let data_dir = unique_temp_dir("kotoha_secret_legacy_no_keychain");
    write_settings(
        &data_dir,
        &serde_json::json!({
            "type": "openai_compatible", "base_url": "https://api.openai.com/v1",
            "model": "gpt-4o-mini", "api_key": OPENAI_KEY, "timeout_ms": 5000
        }),
    );
    let settings_path = data_dir.join("kotoha-settings.json");
    let original = fs::read(&settings_path).unwrap();

    let state =
        AppState::with_secret_store(&data_dir, AppSecretStore::open(FakeKeychain::unavailable()))
            .unwrap();
    let snap = state.snapshot().await;
    // The key works for this session ...
    assert!(snap.secrets.openai_api_key);
    // ... the file still holds the only durable copy, byte for byte ...
    assert!(
        file_is_unchanged(&settings_path, &original),
        "the settings file must be left unchanged"
    );
    assert_eq!(file_count(&data_dir), 1, "no backup or copy may be written");
    // ... and the user is told, without the value.
    let notice = snap.settings_notice.expect("retention notice");
    assert!(notice.contains("left in the settings file"));
    assert!(notice.contains(SECRETS_NOT_PERSISTED_NOTICE));
    assert!(
        !notice.contains(OPENAI_KEY),
        "the notice must not contain the key"
    );

    // Saving other settings works and keeps the legacy field exactly as it was.
    let legacy_field = provider_field(&settings_path, "api_key");
    state
        .complete_first_run_wizard()
        .await
        .expect("other settings can still be saved");
    state
        .switch_translation_provider(openai_config("https://api.openai.com/v2"), None, None)
        .await
        .expect("a change of the same provider and origin can be saved");
    assert!(
        provider_field(&settings_path, "api_key") == legacy_field,
        "a save must keep the legacy key field verbatim"
    );
    assert_eq!(file_count(&data_dir), 1, "no backup or copy may be written");
    let saved = fs::read(&settings_path).unwrap();

    // Changes the kept key would not survive are refused without any side effect.
    let other_origin = state
        .switch_translation_provider(openai_config("https://evil.example/v1"), None, None)
        .await
        .expect_err("another origin is refused");
    let other_type = state
        .switch_translation_provider(
            TranslationProviderConfig::DeepL {
                use_free_endpoint: true,
                timeout_ms: 5_000,
            },
            None,
            None,
        )
        .await
        .expect_err("another provider type is refused");
    let set_key = state
        .set_provider_secret(ProviderSecretKind::OpenAiApiKey, "sk-other".to_owned())
        .await
        .expect_err("replacing the kept key is refused");
    let clear_key = state
        .clear_provider_secret(ProviderSecretKind::OpenAiApiKey)
        .await
        .expect_err("clearing the kept key is refused");
    for err in [other_origin, other_type, set_key, clear_key] {
        assert_eq!(err, LEGACY_SECRETS_LOCKED_MESSAGE);
    }
    let snap = state.snapshot().await;
    assert!(
        snap.secrets.openai_api_key,
        "the kept key must still be usable"
    );
    assert!(
        snap.provider == openai_config("https://api.openai.com/v2"),
        "a refused change must not alter the active provider"
    );
    assert!(
        file_is_unchanged(&settings_path, &saved),
        "a refused change must not touch the settings file"
    );
    drop(state);

    // Once the keychain is available, the key moves there and the file is rewritten.
    let fake = FakeKeychain::new();
    let state = AppState::with_secret_store(&data_dir, store_on(&fake)).unwrap();
    assert!(state.snapshot().await.secrets.openai_api_key);
    assert!(
        fake.get_raw(KEY_REF).as_deref() == Some(OPENAI_KEY),
        "the key must be migrated into the keychain"
    );
    assert!(
        !any_file_contains(&data_dir, OPENAI_KEY),
        "the rewritten settings file must not contain the legacy key"
    );
    // Saving is no longer restricted.
    state
        .switch_translation_provider(
            TranslationProviderConfig::DeepL {
                use_free_endpoint: true,
                timeout_ms: 5_000,
            },
            None,
            None,
        )
        .await
        .expect("saving works once the key is in the keychain");

    let _ = fs::remove_dir_all(&data_dir);
}

#[tokio::test]
async fn over_long_legacy_values_are_not_migrated_and_stay_in_the_file() {
    let data_dir = unique_temp_dir("kotoha_secret_legacy_too_long");
    let too_long = format!("OVERCAP{}", "K".repeat(MAX_SECRET_KEY_LEN));
    write_settings(
        &data_dir,
        &serde_json::json!({
            "type": "deep_l", "api_key": too_long,
            "use_free_endpoint": true, "timeout_ms": 5000
        }),
    );
    let settings_path = data_dir.join("kotoha-settings.json");
    let original = fs::read(&settings_path).unwrap();

    let fake = FakeKeychain::new();
    let state = AppState::with_secret_store(&data_dir, store_on(&fake)).unwrap();
    let snap = state.snapshot().await;
    assert!(
        fake.get_raw("translation.deepl.api_key").is_none(),
        "an over-long value must not reach the keychain"
    );
    assert!(!snap.secrets.deepl_api_key);
    // The rest of the settings is still used.
    assert!(matches!(
        snap.provider,
        TranslationProviderConfig::DeepL { .. }
    ));
    assert!(
        file_is_unchanged(&settings_path, &original),
        "the settings file must be left unchanged"
    );
    assert_eq!(file_count(&data_dir), 1, "no backup or copy may be written");
    let notice = snap.settings_notice.expect("over-long notice");
    assert!(notice.contains("longer than Kotoha accepts"));
    assert!(
        !notice.contains("OVERCAP"),
        "the notice must not echo the value"
    );

    let _ = fs::remove_dir_all(&data_dir);
}

#[tokio::test]
async fn failed_origin_write_during_migration_never_pairs_the_key_with_a_stale_origin() {
    // 0: the old origin record cannot even be deleted; 1: it is deleted, writing the new one
    // fails.
    for origin_writes in [0, 1] {
        let data_dir = unique_temp_dir("kotoha_secret_migration_origin_fail");
        write_settings(
            &data_dir,
            &serde_json::json!({
                "type": "openai_compatible", "base_url": "https://new.example/v1",
                "model": "gpt-4o-mini", "api_key": OPENAI_KEY, "timeout_ms": 5000
            }),
        );
        let fake = FakeKeychain::new();
        // A stale origin record of another host from earlier.
        fake.insert_raw(ORIGIN_REF, "https://stale.example");
        fake.fail_writes_to_after(ORIGIN_REF, origin_writes);

        let state = AppState::with_secret_store(&data_dir, store_on(&fake))
            .expect("a failed migration must not abort startup");
        assert!(
            fake.get_raw(KEY_REF).is_none() || fake.get_raw(ORIGIN_REF).is_none(),
            "the migrated key must never be left next to a stale origin record"
        );
        let snap = state.snapshot().await;
        let notice = snap.settings_notice.expect("re-enter notice");
        assert!(notice.contains("re-enter"));
        assert!(
            !notice.contains(OPENAI_KEY),
            "the notice must not contain the key"
        );

        let _ = fs::remove_dir_all(&data_dir);
    }
}

#[tokio::test]
async fn failed_dependent_restore_never_pairs_the_old_key_with_the_new_origin() {
    const OLD_KEY: &str = "sk-old-rollback-never-leak";
    // Forward step: delete the origin (1st write), store the new origin (2nd). Rollback: clear
    // the origin (3rd), restore the old origin (4th). `None`: no failure.
    for origin_writes in [Some(2), Some(3), None] {
        let data_dir = unique_temp_dir("kotoha_secret_rollback_origin");
        // The keychain holds the old key bound to api.openai.com, but the settings file was
        // tampered to point at another host.
        write_settings(
            &data_dir,
            &serde_json::json!({
                "type": "openai_compatible", "base_url": "https://evil.example/v1",
                "model": "gpt-4o-mini", "timeout_ms": 5000
            }),
        );
        let fake = FakeKeychain::new();
        fake.insert_raw(KEY_REF, OLD_KEY);
        fake.insert_raw(ORIGIN_REF, "https://api.openai.com");
        let state = AppState::with_secret_store(&data_dir, store_on(&fake)).unwrap();
        if let Some(n) = origin_writes {
            fake.fail_writes_to_after(ORIGIN_REF, n);
        }

        // A key the HTTP client rejects as a header value makes the rebuild fail and triggers
        // the rollback.
        state
            .set_provider_secret(ProviderSecretKind::OpenAiApiKey, "sk-new\u{7f}".to_owned())
            .await
            .expect_err("an invalid header value fails the rebuild");

        let old_key_restored = fake.get_raw(KEY_REF).as_deref() == Some(OLD_KEY);
        let new_origin_kept = fake.get_raw(ORIGIN_REF).as_deref() == Some("https://evil.example");
        assert!(
            !(old_key_restored && new_origin_kept),
            "the old key must never be paired with the origin written for the new key"
        );
        if old_key_restored {
            // The old key only comes back together with its own origin record.
            assert!(
                fake.get_raw(ORIGIN_REF).as_deref() == Some("https://api.openai.com"),
                "a restored old key must be paired with its own origin"
            );
            assert!(
                !state.secret_status().await.openai_api_key,
                "the restored old key must not be usable for the tampered host"
            );
        }
        if origin_writes.is_none() {
            assert!(
                old_key_restored
                    && fake.get_raw(ORIGIN_REF).as_deref() == Some("https://api.openai.com"),
                "without failures the old key and its origin are restored together"
            );
        }

        let _ = fs::remove_dir_all(&data_dir);
    }
}

#[tokio::test]
async fn failed_restore_of_the_updated_secret_clears_its_dependents() {
    let data_dir = unique_temp_dir("kotoha_secret_rollback_pairing");
    let fake = FakeKeychain::new();
    let state = AppState::with_secret_store(&data_dir, store_on(&fake)).unwrap();
    state
        .switch_translation_provider(
            TranslationProviderConfig::GasWebhook { timeout_ms: 5_000 },
            None,
            None,
        )
        .await
        .unwrap();
    state
        .set_provider_secret(
            ProviderSecretKind::GasEndpointUrl,
            "https://script.google.com/macros/s/PAIR-OK/exec".to_owned(),
        )
        .await
        .unwrap();
    state
        .set_provider_secret(ProviderSecretKind::GasBearerToken, "pair-token".to_owned())
        .await
        .unwrap();
    assert!(fake.get_raw(GAS_TOKEN_REF).is_some());

    // Storing the invalid endpoint succeeds, writing the old endpoint back fails.
    fake.fail_writes_to_after(GAS_ENDPOINT_REF, 1);
    state
        .set_provider_secret(
            ProviderSecretKind::GasEndpointUrl,
            "ftp://script.google.com/macros/s/PAIR-BAD/exec".to_owned(),
        )
        .await
        .expect_err("invalid scheme");
    // The new endpoint stayed, so the old token must not be written back next to it.
    assert!(
        fake.get_raw(GAS_TOKEN_REF).is_none(),
        "the old dependent secret must not be paired with the new value"
    );

    let _ = fs::remove_dir_all(&data_dir);
}

#[test]
fn origin_mismatch_notice_names_only_the_target_origin() {
    let notice = openai_key_origin_mismatch_notice("https://Evil.Example:8443/v1/hidden-path");
    assert!(notice.contains("https://evil.example:8443"));
    assert!(
        !notice.contains("hidden-path"),
        "the notice must not quote the URL path"
    );
    assert_eq!(
        openai_key_origin_mismatch_notice("https://user@evil.example/v1"),
        OPENAI_KEY_UNRECOGNISED_BASE_URL_NOTICE
    );
}
