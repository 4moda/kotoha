//! Real-HTTP integration tests for `kotoha-setup` model downloader (`src/model_downloader.rs`).

#![allow(clippy::expect_used, clippy::unwrap_used, clippy::too_many_lines)]

mod common;

use std::fs;
use std::path::Path;
use std::time::Duration;

use common::{sha256_hex, unique_temp_dir, LocalDownloadServer, ScriptedResponse};
use kotoha_core::domain::{default_model_catalog, ModelFile, ModelProfile};
use kotoha_setup::{
    cleanup_stale_part_files, part_path_for, DownloadPhase, DownloadProgress, ModelDownloader,
    ModelDownloaderConfig, SetupError, PENDING_RELEASE_MANIFEST_SHA256,
};

#[tokio::test]
async fn downloads_streams_progress_verifies_sha256_and_renames_atomically() {
    let chunk1 = b"KOTOHA_MODEL_HEADER_".to_vec();
    let chunk2 = b"WEIGHTS_PAYLOAD_0123456789".to_vec();
    let mut full_bytes = Vec::new();
    full_bytes.extend_from_slice(&chunk1);
    full_bytes.extend_from_slice(&chunk2);
    let expected_sha = sha256_hex(&full_bytes);

    let server = LocalDownloadServer::start(move |req| {
        if req.target == "/models/fugumt.bin" {
            ScriptedResponse::ok_chunked(vec![chunk1.clone(), chunk2.clone()])
        } else {
            ScriptedResponse::status("404 Not Found", b"not found")
        }
    })
    .await;

    let root = unique_temp_dir("kotoha_dl_pass");
    let _ = fs::remove_dir_all(&root);
    let dest_path = root.join("fugumt/model.bin");

    let downloader = ModelDownloader::new();
    assert!(!downloader.config().allow_unverified_in_dev);

    let mut events: Vec<DownloadProgress> = Vec::new();
    let artifact = downloader
        .download_file_for_model(
            "fugumt-en-ja-int8",
            &format!("{}/models/fugumt.bin", server.base_url),
            &dest_path,
            &expected_sha.to_uppercase(),
            |progress| events.push(progress),
        )
        .await
        .expect("valid download should succeed");

    assert_eq!(artifact.path, dest_path);
    assert_eq!(artifact.bytes_downloaded, full_bytes.len() as u64);
    assert_eq!(artifact.sha256, expected_sha);
    assert!(artifact.verified);
    assert_eq!(fs::read(&dest_path).unwrap(), full_bytes);
    assert!(
        !part_path_for(&dest_path).exists(),
        ".part temporary file must be moved away on completion"
    );

    // Verify lifecycle phases: Connecting -> Downloading... -> Verifying -> Completed
    assert!(
        events.len() >= 4,
        "expected at least 4 progress events, got {events:?}"
    );
    assert_eq!(events.first().unwrap().phase, DownloadPhase::Connecting);
    assert_eq!(events.first().unwrap().model_id, "fugumt-en-ja-int8");
    assert!(events.iter().any(|p| p.phase == DownloadPhase::Downloading
        && p.bytes_downloaded == full_bytes.len() as u64
        && p.total_bytes == Some(full_bytes.len() as u64)));
    assert!(events.iter().any(|p| p.phase == DownloadPhase::Verifying));
    let last = events.last().unwrap();
    assert_eq!(last.phase, DownloadPhase::Completed);
    assert_eq!(last.bytes_downloaded, full_bytes.len() as u64);

    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn deletes_part_file_on_checksum_mismatch_or_http_404_error() {
    let payload = b"CORRUPTED_OR_TAMPERED_WEIGHTS".to_vec();
    let wrong_sha = "f".repeat(64);
    let actual_sha = sha256_hex(&payload);

    let server = LocalDownloadServer::start(move |req| match req.target.as_str() {
        "/models/tampered.bin" => ScriptedResponse::ok_bytes(payload.clone()),
        "/models/missing.bin" => ScriptedResponse::status("404 Not Found", b"missing"),
        "/redir/1" => ScriptedResponse::redirect_302("/redir/2".to_owned()),
        "/redir/2" => ScriptedResponse::redirect_302("/redir/3".to_owned()),
        "/redir/3" => ScriptedResponse::redirect_302("/redir/4".to_owned()),
        "/redir/4" => ScriptedResponse::redirect_302("/redir/5".to_owned()),
        "/redir/5" => ScriptedResponse::redirect_302("/redir/6".to_owned()),
        "/redir/6" => ScriptedResponse::redirect_302("/models/tampered.bin".to_owned()),
        _ => ScriptedResponse::status("404 Not Found", b"unknown"),
    })
    .await;

    let root = unique_temp_dir("kotoha_dl_fail");
    let _ = fs::remove_dir_all(&root);
    let downloader = ModelDownloader::new();

    // 1. Checksum mismatch removes .part and never creates final dest_path
    let mismatch_dest = root.join("mismatch/model.bin");
    let mismatch_err = downloader
        .download_file(
            &format!("{}/models/tampered.bin", server.base_url),
            &mismatch_dest,
            &wrong_sha,
            |_| {},
        )
        .await
        .expect_err("SHA-256 mismatch must fail");

    assert!(
        matches!(
            mismatch_err,
            SetupError::ChecksumMismatch {
                ref path,
                ref expected,
                ref actual,
            } if path == &mismatch_dest && expected == &wrong_sha && actual == &actual_sha
        ),
        "expected ChecksumMismatch, got {mismatch_err:?}"
    );
    assert!(!mismatch_dest.exists());
    assert!(!part_path_for(&mismatch_dest).exists());

    // 2. HTTP 404 returns Network error and leaves no .part or final file
    let not_found_dest = root.join("missing/model.bin");
    let err_404 = downloader
        .download_file(
            &format!("{}/models/missing.bin", server.base_url),
            &not_found_dest,
            &actual_sha,
            |_| {},
        )
        .await
        .expect_err("HTTP 404 must fail");
    assert!(matches!(err_404, SetupError::Network(ref m) if m.contains("404")));
    assert!(!not_found_dest.exists());
    assert!(!part_path_for(&not_found_dest).exists());

    // 3. Exceeding max 5 redirects fails cleanly
    let redir_dest = root.join("redir/model.bin");
    let redir_err = downloader
        .download_file(
            &format!("{}/redir/1", server.base_url),
            &redir_dest,
            &actual_sha,
            |_| {},
        )
        .await
        .expect_err("more than 5 redirects must fail");
    assert!(matches!(redir_err, SetupError::Network(_)));

    // 4. pending-release-manifest is rejected by default (fail-closed)
    let pending_dest = root.join("pending/model.bin");
    let pending_err = downloader
        .download_file(
            &format!("{}/models/tampered.bin", server.base_url),
            &pending_dest,
            PENDING_RELEASE_MANIFEST_SHA256,
            |_| {},
        )
        .await
        .expect_err("pending-release-manifest must be rejected by default");
    assert!(matches!(pending_err, SetupError::InvalidConfig(_)));

    // 5. Explicit allow_unverified_in_dev = true permits pending-release-manifest
    let dev_downloader = ModelDownloader::with_config(ModelDownloaderConfig {
        connect_timeout: Duration::from_secs(30),
        read_timeout: Duration::from_secs(30),
        max_redirects: 5,
        allow_unverified_in_dev: true,
        ..ModelDownloaderConfig::default()
    });
    let dev_artifact = dev_downloader
        .download_file(
            &format!("{}/models/tampered.bin", server.base_url),
            &pending_dest,
            PENDING_RELEASE_MANIFEST_SHA256,
            |_| {},
        )
        .await
        .expect("explicit allow_unverified_in_dev should allow pending manifest");
    assert!(!dev_artifact.verified);
    assert_eq!(dev_artifact.sha256, actual_sha);

    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn rejects_insecure_non_loopback_http_ssrf_and_downgrade_redirects() {
    let valid_sha = "a".repeat(64);
    let root = unique_temp_dir("kotoha_dl_sec");
    let _ = fs::remove_dir_all(&root);
    let downloader = ModelDownloader::new();

    // Non-loopback plain http:// rejected
    let non_loopback_err = downloader
        .download_file(
            "http://example.com/model.bin",
            &root.join("a.bin"),
            &valid_sha,
            |_| {},
        )
        .await
        .expect_err("plain http on non-loopback host must be rejected");
    assert!(matches!(non_loopback_err, SetupError::SecurityViolation(_)));

    // Link-local / cloud metadata / private / unspecified IPs rejected even on https://
    for bad_url in [
        "http://169.254.169.254/latest/meta-data",
        "https://169.254.169.254/model.bin",
        "https://[fe80::1]/model.bin",
        "https://metadata.google.internal/computeMetadata/v1/",
        "https://10.0.0.1/model.bin",
        "https://172.16.0.1/model.bin",
        "https://172.31.255.254/model.bin",
        "https://192.168.1.10/model.bin",
        "https://0.0.0.0/model.bin",
        "https://[fc00::1]/model.bin",
        "https://[fd12:3456::1]/model.bin",
        "https://[::]/model.bin",
        "https://user:pass@huggingface.co/model.bin",
        "ftp://huggingface.co/model.bin",
    ] {
        let err = downloader
            .download_file(bad_url, &root.join("ssrf.bin"), &valid_sha, |_| {})
            .await
            .expect_err("insecure or SSRF URL must be rejected");
        assert!(
            matches!(err, SetupError::SecurityViolation(_)),
            "URL {bad_url} should fail with SecurityViolation, got {err:?}"
        );
    }

    // Loopback URLs remain permitted for local testing
    assert!(ModelDownloader::validate_download_url("http://127.0.0.1:8080/model.bin").is_ok());
    assert!(ModelDownloader::validate_download_url("http://[::1]:8080/model.bin").is_ok());
    assert!(ModelDownloader::validate_download_url("http://localhost:8080/model.bin").is_ok());

    // Redirect from loopback server to link-local metadata IP is blocked before connecting
    let ssrf_server = LocalDownloadServer::start(|_| {
        ScriptedResponse::redirect_302("http://169.254.169.254/latest/meta-data".to_owned())
    })
    .await;
    let redir_ssrf_err = downloader
        .download_file(
            &format!("{}/model.bin", ssrf_server.base_url),
            &root.join("redir_ssrf.bin"),
            &valid_sha,
            |_| {},
        )
        .await
        .expect_err("redirect to metadata IP must be blocked");
    assert!(matches!(
        redir_ssrf_err,
        SetupError::SecurityViolation(_) | SetupError::Network(_)
    ));

    let _ = fs::remove_dir_all(&root);
}

#[cfg(unix)]
#[tokio::test]
async fn does_not_follow_preexisting_part_symlink_during_download() {
    use std::os::unix::fs::symlink;

    let payload = b"SAFE_DOWNLOAD_BYTES".to_vec();
    let expected_sha = sha256_hex(&payload);
    let server =
        LocalDownloadServer::start(move |_| ScriptedResponse::ok_bytes(payload.clone())).await;

    let root = unique_temp_dir("kotoha_dl_symlink");
    let _ = fs::remove_dir_all(&root);
    let model_dir = root.join("model");
    fs::create_dir_all(&model_dir).unwrap();

    let victim_file = root.join("victim.txt");
    fs::write(&victim_file, b"untouched").unwrap();

    let dest_path = model_dir.join("model.bin");
    let predictable_part = part_path_for(&dest_path);
    symlink(&victim_file, &predictable_part).unwrap();

    let downloader = ModelDownloader::new();
    let artifact = downloader
        .download_file(
            &format!("{}/model.bin", server.base_url),
            &dest_path,
            &expected_sha,
            |_| {},
        )
        .await
        .expect("unique create_new .part file must succeed without touching symlink");

    assert_eq!(artifact.path, dest_path);
    assert_eq!(fs::read(&victim_file).unwrap(), b"untouched");
    assert!(!has_leftover_part_files(&model_dir));

    let _ = fs::remove_dir_all(&root);
}

fn has_leftover_part_files(dir: &Path) -> bool {
    fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .any(|entry| {
            let path = entry.path();
            path.extension()
                .and_then(|ext| ext.to_str())
                .is_some_and(|ext| ext.eq_ignore_ascii_case("part"))
                && entry
                    .file_name()
                    .to_str()
                    .is_some_and(|name| name != "model.bin.part")
        })
}

#[tokio::test]
async fn rejects_content_length_above_catalog_size_with_margin_before_streaming() {
    let body = vec![7u8; 4096];
    let sha = sha256_hex(&body);
    let server =
        LocalDownloadServer::start(move |_| ScriptedResponse::ok_bytes(body.clone())).await;

    let root = unique_temp_dir("kotoha_dl_size");
    let _ = fs::remove_dir_all(&root);
    let dest = root.join("m/model.bin");
    let url = format!("{}/m.bin", server.base_url);

    // Catalog says 1000 bytes (limit 1250 with margin) but the server declares 4096.
    let err = ModelDownloader::new()
        .download_file_with_expected_size("m", &url, &dest, &sha, Some(1000), |_| {})
        .await
        .expect_err("oversized Content-Length must be rejected");
    assert!(matches!(err, SetupError::Network(_)), "{err:?}");
    assert!(!dest.exists());
    assert!(!has_leftover_part_files(dest.parent().unwrap_or(&root)));

    // A generous estimate lets the same download succeed.
    let artifact = ModelDownloader::new()
        .download_file_with_expected_size("m", &url, &dest, &sha, Some(4000), |_| {})
        .await
        .expect("within margin must succeed");
    assert_eq!(artifact.bytes_downloaded, 4096);

    // The hard cap applies even without a catalog estimate.
    let capped = ModelDownloader::with_config(ModelDownloaderConfig {
        max_download_bytes: 100,
        ..ModelDownloaderConfig::default()
    });
    let err = capped
        .download_file_for_model("m", &url, &root.join("c/model.bin"), &sha, |_| {})
        .await
        .expect_err("hard cap must be enforced");
    assert!(matches!(err, SetupError::Network(_)), "{err:?}");

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn cleanup_stale_part_files_removes_only_part_files() {
    let root = unique_temp_dir("kotoha_dl_cleanup");
    let _ = fs::remove_dir_all(&root);
    let model_dir = root.join("fugumt");
    fs::create_dir_all(&model_dir).unwrap();
    fs::write(model_dir.join("model.bin.123.1.part"), b"partial").unwrap();
    fs::write(model_dir.join("model.bin"), b"done").unwrap();
    fs::write(root.join("stray.part"), b"x").unwrap();

    assert_eq!(cleanup_stale_part_files(&root), 2);
    assert!(model_dir.join("model.bin").exists());
    assert!(!model_dir.join("model.bin.123.1.part").exists());
    assert!(!root.join("stray.part").exists());
    assert_eq!(cleanup_stale_part_files(&root.join("missing")), 0);

    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn aborts_mid_stream_when_body_exceeds_limit_without_a_content_length() {
    // Chunked transfer: no Content-Length, so only the in-stream check can stop this.
    let chunks = vec![vec![1u8; 700], vec![2u8; 700], vec![3u8; 700]];
    let full: Vec<u8> = chunks.iter().flatten().copied().collect();
    let sha = sha256_hex(&full);
    let chunks_for_server = chunks.clone();
    let server = LocalDownloadServer::start(move |_| ScriptedResponse {
        omit_content_length: true,
        ..ScriptedResponse::ok_chunked(chunks_for_server.clone())
    })
    .await;

    let root = unique_temp_dir("kotoha_dl_midstream");
    let _ = fs::remove_dir_all(&root);
    let dest = root.join("m/model.bin");
    let url = format!("{}/m.bin", server.base_url);

    // Limit is 1000 + 25% = 1250 bytes; the 2nd chunk already crosses 1400.
    let mut max_seen = 0;
    let err = ModelDownloader::new()
        .download_file_with_expected_size("m", &url, &dest, &sha, Some(1000), |p| {
            max_seen = max_seen.max(p.bytes_downloaded);
        })
        .await
        .expect_err("body larger than the limit must abort mid-stream");
    assert!(matches!(err, SetupError::Network(_)), "{err:?}");
    assert!(
        max_seen <= 1250,
        "stopped before exceeding the limit: {max_seen}"
    );
    assert!(!dest.exists());
    assert!(!has_leftover_part_files(dest.parent().unwrap_or(&root)));

    // The hard cap is enforced mid-stream as well.
    let capped = ModelDownloader::with_config(ModelDownloaderConfig {
        max_download_bytes: 1000,
        ..ModelDownloaderConfig::default()
    });
    let err = capped
        .download_file_for_model("m", &url, &root.join("c/model.bin"), &sha, |_| {})
        .await
        .expect_err("hard cap must apply mid-stream");
    assert!(matches!(err, SetupError::Network(_)), "{err:?}");

    let _ = fs::remove_dir_all(&root);
}

// ---- Multi-file model downloads (`ModelDownloader::download_model`) ----

fn sample_profile(model_id: &str, files: Vec<ModelFile>) -> ModelProfile {
    let mut profile = default_model_catalog()
        .into_iter()
        .next()
        .expect("built-in catalog is not empty");
    model_id.clone_into(&mut profile.model_id);
    profile.size_mb = 1;
    profile.files = files;
    profile
}

fn file_entry(base_url: &str, path: &str, body: &[u8]) -> ModelFile {
    ModelFile {
        path: path.to_owned(),
        url: format!("{base_url}/files/{path}"),
        size_bytes: Some(body.len() as u64),
        sha256: sha256_hex(body),
    }
}

fn ct2_layout() -> Vec<(&'static str, Vec<u8>)> {
    vec![
        ("model.bin", b"CT2-WEIGHTS-0123456789".to_vec()),
        ("config.json", b"{\"add_source_bos\": false}".to_vec()),
        ("shared_vocabulary.json", b"[\"<s>\", \"</s>\"]".to_vec()),
        ("source.spm", b"spm-source".to_vec()),
        ("tokenizer/target.spm", b"spm-target".to_vec()),
    ]
}

async fn serve_layout(layout: Vec<(&'static str, Vec<u8>)>) -> LocalDownloadServer {
    LocalDownloadServer::start(move |req| {
        layout
            .iter()
            .find(|(path, _)| req.target == format!("/files/{path}"))
            .map_or_else(
                || ScriptedResponse::status("404 Not Found", b"not found"),
                |(_, body)| ScriptedResponse::ok_bytes(body.clone()),
            )
    })
    .await
}

fn has_work_dirs(root: &Path) -> bool {
    fs::read_dir(root)
        .into_iter()
        .flatten()
        .flatten()
        .any(|e| e.file_name().to_string_lossy().starts_with('.'))
}

#[tokio::test]
async fn download_model_fetches_every_manifest_file_and_verifies_each_digest() {
    let layout = ct2_layout();
    let server = serve_layout(layout.clone()).await;
    let files: Vec<ModelFile> = layout
        .iter()
        .map(|(path, body)| file_entry(&server.base_url, path, body))
        .collect();
    let total: u64 = layout.iter().map(|(_, b)| b.len() as u64).sum();
    let profile = sample_profile("multi-file-int8", files);

    let root = unique_temp_dir("kotoha_dl_multi");
    let _ = fs::remove_dir_all(&root);
    let mut events: Vec<DownloadProgress> = Vec::new();
    let downloaded = ModelDownloader::new()
        .download_model(&profile, &root, |p| events.push(p))
        .await
        .expect("multi-file download must succeed");

    assert!(downloaded.verified);
    assert_eq!(downloaded.dir, root.join("multi-file-int8"));
    assert_eq!(downloaded.bytes_downloaded, total);
    assert_eq!(downloaded.files.len(), layout.len());
    for (path, body) in &layout {
        let on_disk = path
            .split('/')
            .fold(downloaded.dir.clone(), |acc, part| acc.join(part));
        assert_eq!(&fs::read(&on_disk).unwrap(), body);
    }
    assert!(downloaded
        .files
        .iter()
        .all(|f| f.path.starts_with(&downloaded.dir)));
    assert_eq!(server.requests().len(), layout.len());

    // Aggregate progress: monotonic, bounded by the manifest total, one final Completed event.
    let mut last = 0;
    for event in &events {
        assert!(
            event.bytes_downloaded >= last,
            "progress must not go backwards"
        );
        assert_eq!(event.total_bytes, Some(total));
        last = event.bytes_downloaded;
    }
    let completed: Vec<_> = events
        .iter()
        .filter(|e| e.phase == DownloadPhase::Completed)
        .collect();
    assert_eq!(completed.len(), 1);
    assert_eq!(
        events.last().map(|e| e.phase),
        Some(DownloadPhase::Completed)
    );
    assert_eq!(completed[0].bytes_downloaded, total);
    assert!(!has_work_dirs(&root));

    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn download_model_refuses_pending_digests_by_default_without_any_request() {
    let layout = ct2_layout();
    let server = serve_layout(layout.clone()).await;
    let mut files: Vec<ModelFile> = layout
        .iter()
        .map(|(path, body)| file_entry(&server.base_url, path, body))
        .collect();
    // Only the last file is still pending: the whole model must still be refused.
    if let Some(last) = files.last_mut() {
        last.sha256 = PENDING_RELEASE_MANIFEST_SHA256.to_owned();
        last.size_bytes = None;
    }
    let profile = sample_profile("pending-int8", files);
    let root = unique_temp_dir("kotoha_dl_multi_pending");
    let _ = fs::remove_dir_all(&root);

    let downloader = ModelDownloader::new();
    assert!(!downloader.config().allow_unverified_in_dev);
    let err = downloader
        .download_model(&profile, &root, |_| {})
        .await
        .expect_err("pending digest must be refused by default");
    assert!(matches!(err, SetupError::InvalidConfig(_)));
    assert!(server.requests().is_empty(), "nothing may be fetched");
    assert!(!root.join("pending-int8").exists());

    // The shipped catalog is refused the same way, for every model.
    for builtin in default_model_catalog() {
        let err = downloader
            .download_model(&builtin, &root, |_| {})
            .await
            .expect_err("built-in pending catalog entry must be refused by default");
        assert!(matches!(err, SetupError::InvalidConfig(_)));
    }
    assert!(!root.exists() || fs::read_dir(&root).unwrap().next().is_none());

    // The explicit development override still downloads, but reports `verified = false`.
    let dev = ModelDownloader::with_config(ModelDownloaderConfig {
        allow_unverified_in_dev: true,
        ..ModelDownloaderConfig::default()
    });
    let dev_model = dev
        .download_model(&profile, &root, |_| {})
        .await
        .expect("dev override allows pending digests");
    assert!(!dev_model.verified);
    assert_eq!(
        dev_model.files.iter().filter(|f| f.verified).count(),
        layout.len() - 1
    );

    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn download_model_failure_leaves_previous_install_untouched_and_no_staging_dirs() {
    let layout = ct2_layout();
    let server = serve_layout(layout.clone()).await;
    let mut files: Vec<ModelFile> = layout
        .iter()
        .map(|(path, body)| file_entry(&server.base_url, path, body))
        .collect();
    let root = unique_temp_dir("kotoha_dl_multi_atomic");
    let _ = fs::remove_dir_all(&root);
    let model_dir = root.join("atomic-int8");
    fs::create_dir_all(&model_dir).unwrap();
    fs::write(model_dir.join("model.bin"), b"previous install").unwrap();

    // Tampered digest on the 3rd file: earlier files downloaded fine, but nothing is committed.
    files[2].sha256 = "0".repeat(64);
    let profile = sample_profile("atomic-int8", files.clone());
    let err = ModelDownloader::new()
        .download_model(&profile, &root, |_| {})
        .await
        .expect_err("checksum mismatch must fail the whole model");
    assert!(matches!(err, SetupError::ChecksumMismatch { .. }));
    assert_eq!(
        fs::read(model_dir.join("model.bin")).unwrap(),
        b"previous install"
    );
    assert!(!model_dir.join("config.json").exists());
    assert!(!has_work_dirs(&root));

    // Size mismatch against the manifest is refused too (digest matches, size is wrong).
    files[2].sha256 = sha256_hex(&layout[2].1);
    files[2].size_bytes = Some(layout[2].1.len() as u64 + 1);
    let profile = sample_profile("atomic-int8", files.clone());
    let err = ModelDownloader::new()
        .download_model(&profile, &root, |_| {})
        .await
        .expect_err("size mismatch must fail the whole model");
    assert!(matches!(err, SetupError::InvalidConfig(_)));
    assert_eq!(
        fs::read(model_dir.join("model.bin")).unwrap(),
        b"previous install"
    );
    assert!(!has_work_dirs(&root));

    // A correct manifest replaces the previous install as a whole.
    files[2].size_bytes = Some(layout[2].1.len() as u64);
    let profile = sample_profile("atomic-int8", files);
    ModelDownloader::new()
        .download_model(&profile, &root, |_| {})
        .await
        .expect("valid manifest must replace the install");
    assert_eq!(fs::read(model_dir.join("model.bin")).unwrap(), layout[0].1);
    assert!(model_dir.join("config.json").exists());
    assert!(!has_work_dirs(&root));

    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn download_model_rejects_unsafe_paths_duplicates_and_urls_before_fetching() {
    let layout = ct2_layout();
    let server = serve_layout(layout.clone()).await;
    let good = file_entry(&server.base_url, "model.bin", &layout[0].1);
    let root = unique_temp_dir("kotoha_dl_multi_reject");
    let _ = fs::remove_dir_all(&root);
    let downloader = ModelDownloader::new();

    for bad_path in ["../escape.bin", "/abs.bin", "a/../b", ".hidden", "a\\b"] {
        let mut bad = good.clone();
        bad.path = bad_path.to_owned();
        let profile = sample_profile("reject-int8", vec![good.clone(), bad]);
        let err = downloader
            .download_model(&profile, &root, |_| {})
            .await
            .expect_err("unsafe path must be refused");
        assert!(matches!(err, SetupError::InvalidConfig(_)));
    }

    let dup = sample_profile("reject-int8", vec![good.clone(), good.clone()]);
    assert!(matches!(
        downloader.download_model(&dup, &root, |_| {}).await,
        Err(SetupError::InvalidConfig(_))
    ));

    let mut insecure = good.clone();
    insecure.url = "http://example.com/model.bin".to_owned();
    let insecure = sample_profile("reject-int8", vec![insecure]);
    assert!(matches!(
        downloader.download_model(&insecure, &root, |_| {}).await,
        Err(SetupError::SecurityViolation(_))
    ));

    let empty = sample_profile("reject-int8", Vec::new());
    assert!(matches!(
        downloader.download_model(&empty, &root, |_| {}).await,
        Err(SetupError::InvalidConfig(_))
    ));

    let bad_id = sample_profile("../evil", vec![good]);
    assert!(matches!(
        downloader.download_model(&bad_id, &root, |_| {}).await,
        Err(SetupError::InvalidConfig(_))
    ));

    assert!(server.requests().is_empty(), "nothing may be fetched");
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn cleanup_stale_part_files_removes_interrupted_staging_dirs() {
    let root = unique_temp_dir("kotoha_dl_cleanup_staging");
    let _ = fs::remove_dir_all(&root);
    let staging = root.join(".fugumt-en-ja-int8.staging-123-1");
    let old = root.join(".fugumt-en-ja-int8.old-123-2");
    let model_dir = root.join("fugumt-en-ja-int8");
    for dir in [&staging, &old, &model_dir] {
        fs::create_dir_all(dir).unwrap();
    }
    fs::write(staging.join("model.bin.1.1.part"), b"partial").unwrap();
    fs::write(old.join("model.bin"), b"old").unwrap();
    fs::write(model_dir.join("model.bin"), b"done").unwrap();

    assert_eq!(cleanup_stale_part_files(&root), 2);
    assert!(!staging.exists());
    assert!(!old.exists());
    assert!(model_dir.join("model.bin").exists());

    let _ = fs::remove_dir_all(&root);
}
