//! End-to-end check of the OpenAI-compatible key's origin binding: the translator is built
//! through the real `AppState` factory path and sends a request to a local HTTP server, which
//! records whether an `Authorization` header arrived.
//!
//! Every test uses [`support::FakeKeychain`]; the real OS keychain is never touched.

#![allow(clippy::expect_used, clippy::unwrap_used)]

mod support;

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use kotoha_app_lib::state::AppState;
use kotoha_core::domain::{
    LanguageCode, ProviderSecretKind, SpeakerKey, TranslateContext, TranslationProviderConfig,
    TranslationRequest, UtteranceId,
};
use support::{store_on, unique_temp_dir, FakeKeychain};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::oneshot;

const KEY: &str = "sk-origin-e2e-never-leak";
const KEY_REF: &str = "translation.openai_compatible.api_key";
const ORIGIN_REF: &str = "translation.openai_compatible.api_key_origin";

/// What the local server saw in the single request it served.
struct Captured {
    path: String,
    authorization: Option<String>,
}

/// Awaits the request the one-shot server saw, failing (instead of hanging the whole test run)
/// when nothing ever connected to it.
async fn await_request(rx: oneshot::Receiver<Captured>) -> Captured {
    tokio::time::timeout(Duration::from_secs(15), rx)
        .await
        .expect("the local server received no request in time")
        .expect("the local server task ended without reporting a request")
}

/// Serves exactly one OpenAI-style chat completion on 127.0.0.1 and reports the request.
async fn one_shot_server() -> (u16, oneshot::Receiver<Captured>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let (tx, rx) = oneshot::channel();
    tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut buf = Vec::new();
        let mut chunk = [0_u8; 4096];
        let header_end = loop {
            let n = socket.read(&mut chunk).await.unwrap();
            assert!(n > 0, "connection closed before the request headers ended");
            buf.extend_from_slice(&chunk[..n]);
            if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                break pos + 4;
            }
        };
        let head = String::from_utf8_lossy(&buf[..header_end]).into_owned();
        let mut lines = head.split("\r\n");
        let path = lines
            .next()
            .and_then(|l| l.split(' ').nth(1))
            .unwrap_or_default()
            .to_owned();
        let mut authorization = None;
        let mut content_length = 0_usize;
        for line in lines {
            if let Some((name, value)) = line.split_once(':') {
                let value = value.trim().to_owned();
                if name.eq_ignore_ascii_case("authorization") {
                    authorization = Some(value);
                } else if name.eq_ignore_ascii_case("content-length") {
                    content_length = value.parse().unwrap_or(0);
                }
            }
        }
        while buf.len() < header_end + content_length {
            let n = socket.read(&mut chunk).await.unwrap();
            if n == 0 {
                break;
            }
            buf.extend_from_slice(&chunk[..n]);
        }
        let body = r#"{"choices":[{"message":{"role":"assistant","content":"こんにちは"}}]}"#;
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        socket.write_all(response.as_bytes()).await.unwrap();
        socket.shutdown().await.ok();
        let _ = tx.send(Captured {
            path,
            authorization,
        });
    });
    (port, rx)
}

fn write_openai_settings(data_dir: &Path, base_url: &str) {
    fs::create_dir_all(data_dir).unwrap();
    let mut doc = serde_json::to_value(kotoha_setup::AppSettings::default()).unwrap();
    doc["translation_provider"] = serde_json::json!({
        "type": "openai_compatible", "base_url": base_url,
        "model": "test-model", "timeout_ms": 5000
    });
    fs::write(
        data_dir.join("kotoha-settings.json"),
        serde_json::to_string(&doc).unwrap(),
    )
    .unwrap();
}

fn request() -> TranslationRequest {
    TranslationRequest {
        utterance_id: UtteranceId(1),
        speaker_key: SpeakerKey::new("mumble", 1),
        speaker_name: "Alice".to_owned(),
        text: "hello".to_owned(),
        src_lang: LanguageCode::new("en").unwrap(),
        tgt_lang: LanguageCode::new("ja").unwrap(),
        context: TranslateContext {
            recent_history: Vec::new(),
            glossary: BTreeMap::new(),
        },
    }
}

/// Which origin record is preloaded next to the key.
#[derive(Clone, Copy)]
enum StoredOrigin {
    /// The origin of the local server (matches).
    Matching,
    /// A different host.
    Foreign,
    /// The local server's host with another port.
    OtherPort,
    /// No origin record at all.
    Missing,
}

/// Starts `AppState` (the startup factory path) against a fresh local server with the key and
/// the `stored` origin preloaded in the fake keychain, translates once and returns the request
/// the server saw.
async fn startup_request(stored: StoredOrigin) -> Captured {
    let (port, rx) = one_shot_server().await;
    let data_dir = unique_temp_dir("kotoha_origin_e2e");
    write_openai_settings(&data_dir, &format!("http://127.0.0.1:{port}/v1"));
    let fake = FakeKeychain::new();
    fake.insert_raw(KEY_REF, KEY);
    let origin = match stored {
        StoredOrigin::Matching => Some(format!("http://127.0.0.1:{port}")),
        StoredOrigin::Foreign => Some("https://api.openai.com".to_owned()),
        StoredOrigin::OtherPort => Some(format!("http://127.0.0.1:{}", port.wrapping_add(1))),
        StoredOrigin::Missing => None,
    };
    if let Some(origin) = origin {
        fake.insert_raw(ORIGIN_REF, &origin);
    }

    let state = AppState::with_secret_store(&data_dir, store_on(&fake)).unwrap();
    let result = state
        .translator_manager()
        .translate(request())
        .await
        .expect("the local server answers every request");
    assert_eq!(result.translated_text, "こんにちは");
    let captured = await_request(rx).await;
    assert_eq!(captured.path, "/v1/chat/completions");
    let _ = fs::remove_dir_all(&data_dir);
    captured
}

fn carries_key(captured: &Captured) -> bool {
    captured.authorization.as_deref() == Some(format!("Bearer {KEY}").as_str())
}

#[tokio::test]
async fn key_is_sent_when_the_stored_origin_matches() {
    let captured = startup_request(StoredOrigin::Matching).await;
    assert!(
        carries_key(&captured),
        "the key must be sent to the origin it was stored for"
    );
}

#[tokio::test]
async fn key_is_not_sent_to_a_foreign_origin() {
    let captured = startup_request(StoredOrigin::Foreign).await;
    assert!(
        captured.authorization.is_none(),
        "no Authorization header may reach a foreign origin"
    );
}

#[tokio::test]
async fn key_is_not_sent_without_an_origin_record() {
    let captured = startup_request(StoredOrigin::Missing).await;
    assert!(
        captured.authorization.is_none(),
        "no Authorization header may be sent without an origin record"
    );
}

#[tokio::test]
async fn key_is_not_sent_when_only_the_port_differs() {
    let captured = startup_request(StoredOrigin::OtherPort).await;
    assert!(
        captured.authorization.is_none(),
        "no Authorization header may reach another port"
    );
}

fn openai_config(port: u16) -> TranslationProviderConfig {
    TranslationProviderConfig::OpenAiCompatible {
        base_url: format!("http://127.0.0.1:{port}/v1"),
        model: "test-model".to_owned(),
        timeout_ms: 5000,
    }
}

#[tokio::test]
async fn origin_is_checked_against_the_config_passed_to_create() {
    // One factory serves two configs: the key is bound to `bound`'s origin only.
    let (bound_port, bound_rx) = one_shot_server().await;
    let (other_port, other_rx) = one_shot_server().await;
    let data_dir = unique_temp_dir("kotoha_origin_e2e_create");
    write_openai_settings(&data_dir, &format!("http://127.0.0.1:{bound_port}/v1"));
    let fake = FakeKeychain::new();
    fake.insert_raw(KEY_REF, KEY);
    fake.insert_raw(ORIGIN_REF, &format!("http://127.0.0.1:{bound_port}"));
    let state = AppState::with_secret_store(&data_dir, store_on(&fake)).unwrap();
    let factory = state.translator_factory();

    let bound = factory.create(&openai_config(bound_port)).unwrap();
    bound.translate(request()).await.unwrap();
    assert!(
        carries_key(&await_request(bound_rx).await),
        "the key must be sent to the origin it was stored for"
    );

    let other = factory.create(&openai_config(other_port)).unwrap();
    other.translate(request()).await.unwrap();
    assert!(
        await_request(other_rx).await.authorization.is_none(),
        "the same factory must not send the key to another origin"
    );

    let _ = fs::remove_dir_all(&data_dir);
}

#[tokio::test]
async fn key_entered_at_runtime_is_sent_after_the_rebuild() {
    // Runtime path: the provider is rebuilt by `set_provider_secret` (`translator_factory`).
    let (port, rx) = one_shot_server().await;
    let data_dir = unique_temp_dir("kotoha_origin_e2e_runtime");
    write_openai_settings(&data_dir, &format!("http://127.0.0.1:{port}/v1"));
    let fake = FakeKeychain::new();
    let state = Arc::new(AppState::with_secret_store(&data_dir, store_on(&fake)).unwrap());
    state
        .set_provider_secret(ProviderSecretKind::OpenAiApiKey, KEY.to_owned())
        .await
        .unwrap();
    state
        .translator_manager()
        .translate(request())
        .await
        .unwrap();
    let captured = await_request(rx).await;
    assert!(
        carries_key(&captured),
        "a key entered for the active origin must be sent"
    );
    let _ = fs::remove_dir_all(&data_dir);
}
