//! Integration tests for `kotoha-core` pipeline orchestration (`src/application/pipeline.rs`).

#![allow(clippy::expect_used, clippy::unwrap_used, clippy::too_many_lines)]

mod common;

use std::collections::BTreeMap;
use std::sync::atomic::Ordering as AtomicOrdering;
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use common::{
    test_endpoint, CapturingTranslator, DelayByUtteranceTranslator,
    DelayedFailingOrTaggedTranslator, FailingSubtitleSink, FlakySttEngine, HangingSttEngine,
    HoldingSink, HotwordTrackingSttEngine, PanicOnceSink, RendezvousSttEngine, ScriptedSttEngine,
    ScriptedTranslator, SttScript, TranslatorScript, UnavailableSttEngine,
};
use kotoha_core::application::{
    PipelineConfig, PipelineService, TranslatorManager, TRANSLATION_SKIPPED_REASON,
};
use kotoha_core::domain::{
    AudioChunk, AudioInputEvent, CoreError, LanguageCode, MergedGlossary, Resampler, SpeakerKey,
    SttDecodingMethod, SubtitleStage, TranslationProviderConfig, UtteranceId,
};
use kotoha_core::infrastructure::{
    connect_local_socket, AudioPreprocessor, CollectingSubtitleSink, IpcServerAdapter,
    MockSttEngine, MockTranslator, StreamResampler,
};
use kotoha_protocol::{encode_frame, Message, TalkingStateKind};
use tokio::io::AsyncWriteExt;
use tokio::sync::{mpsc, oneshot, watch};

#[tokio::test]
async fn end_to_end_ipc_server_to_pipeline_and_three_stage_subtitles() {
    let endpoint = test_endpoint("e2e");
    let server = IpcServerAdapter::new(endpoint.clone());
    let (event_tx, event_rx) = mpsc::channel::<AudioInputEvent>(64);
    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let (ready_tx, ready_rx) = oneshot::channel();

    let server_task =
        tokio::spawn(async move { server.run(event_tx, shutdown_rx, Some(ready_tx)).await });
    ready_rx.await.expect("IPC server ready");

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&endpoint)
            .expect("socket metadata")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600, "Unix socket permissions must be 0600");
    }

    let translator_mgr = Arc::new(TranslatorManager::new(
        Arc::new(MockTranslator::new("mock", "[JA] ")),
        TranslationProviderConfig::Mock {
            prefix: "[JA] ".to_owned(),
        },
    ));
    let stt_engine = Arc::new(MockSttEngine::new(0.01, 2));
    let sink = Arc::new(CollectingSubtitleSink::new());
    let resampler_factory = AudioPreprocessor::resampler_factory();

    let mut pipeline = PipelineService::new(
        PipelineConfig::new(
            LanguageCode::new("en").expect("src lang"),
            LanguageCode::new("ja").expect("tgt lang"),
        ),
        stt_engine,
        translator_mgr,
        sink.clone(),
        resampler_factory,
    );

    let pipeline_task = tokio::spawn(async move { pipeline.run(event_rx).await });

    // Connect a synthetic client over real OS IPC
    let mut client = connect_local_socket(&endpoint)
        .await
        .expect("connect to IPC server");

    let send_msg = |msg: Message| encode_frame(&msg).expect("encode frame");

    client
        .write_all(&send_msg(Message::Hello {
            app_name: "mumble".to_owned(),
            plugin_version: "0.1.0".to_owned(),
        }))
        .await
        .expect("send hello");

    client
        .write_all(&send_msg(Message::UserInfo {
            user_id: 7,
            name: "Alice".to_owned(),
        }))
        .await
        .expect("send user info");

    client
        .write_all(&send_msg(Message::TalkingState {
            user_id: 7,
            state: TalkingStateKind::Talking,
        }))
        .await
        .expect("send talking");

    // Send 2 non-silent 48 kHz stereo frames -> MockSttEngine emits Interim on frame 1, Final on frame 2
    let speech_frame = vec![0.25_f32; 960 * 2]; // 20ms @ 48kHz stereo
    for seq in 0..2 {
        client
            .write_all(&send_msg(Message::AudioFrame {
                user_id: 7,
                seq,
                sample_rate: 48_000,
                channels: 2,
                flags: 0x0001,
                pcm_samples: speech_frame.clone(),
            }))
            .await
            .expect("send audio frame");
    }

    // Send a 3rd active frame followed by UserRemoved -> flushes active partial into Final + Translated
    client
        .write_all(&send_msg(Message::AudioFrame {
            user_id: 7,
            seq: 2,
            sample_rate: 48_000,
            channels: 2,
            flags: 0x0001,
            pcm_samples: speech_frame,
        }))
        .await
        .expect("send audio frame 3");

    client
        .write_all(&send_msg(Message::Heartbeat))
        .await
        .expect("send heartbeat");

    client
        .write_all(&send_msg(Message::UserRemoved { user_id: 7 }))
        .await
        .expect("send user removed");

    // Wait for both utterances to finish all 3 subtitle stages before sending SourceReset
    // (which advances the source epoch and clears subtitles).
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if sink.entries().await.len() >= 6 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("two utterances should complete 3-stage subtitles before SourceReset");

    client
        .write_all(&send_msg(Message::SourceReset))
        .await
        .expect("send source reset");

    drop(client);

    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if sink.cleared_sources().await.contains(&"mumble".to_owned()) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("SourceReset should invoke clear_source");

    let _ = shutdown_tx.send(true);
    server_task.await.expect("server join").expect("server ok");
    pipeline_task
        .await
        .expect("pipeline join")
        .expect("pipeline ok");

    #[cfg(unix)]
    assert!(
        !std::path::Path::new(&endpoint).exists(),
        "Unix socket file must be cleaned up on graceful shutdown"
    );

    let entries = sink.entries().await;
    assert!(
        entries.len() >= 6,
        "expected Interim + Final + Translated for 2 utterances, got {}",
        entries.len()
    );

    let utt1_entries: Vec<_> = entries
        .iter()
        .filter(|e| e.utterance_id == UtteranceId(1))
        .collect();
    assert_eq!(utt1_entries.len(), 3);
    assert_eq!(utt1_entries[0].stage, SubtitleStage::Interim);
    assert_eq!(
        utt1_entries[1].stage,
        SubtitleStage::FinalPendingTranslation
    );
    assert_eq!(utt1_entries[2].stage, SubtitleStage::Translated);
    assert_eq!(utt1_entries[0].speaker_name, "Alice");
    assert!(utt1_entries[2]
        .translated_text
        .as_deref()
        .is_some_and(|t| t.starts_with("[JA] ")));

    let utt2_entries: Vec<_> = entries
        .iter()
        .filter(|e| e.utterance_id == UtteranceId(2))
        .collect();
    assert_eq!(utt2_entries.len(), 3);
    assert_eq!(utt2_entries[0].stage, SubtitleStage::Interim);
    assert_eq!(
        utt2_entries[1].stage,
        SubtitleStage::FinalPendingTranslation
    );
    assert_eq!(utt2_entries[2].stage, SubtitleStage::Translated);

    let cleared = sink.cleared_sources().await;
    assert!(cleared.contains(&"mumble".to_owned()));
}

#[tokio::test]
async fn pipeline_passes_active_glossary_to_translation_context_and_stt_hotwords() {
    let stt = Arc::new(HotwordTrackingSttEngine::new());
    let captured_requests = Arc::new(StdMutex::new(Vec::new()));
    let translator = Arc::new(CapturingTranslator {
        captured_requests: Arc::clone(&captured_requests),
    });
    let translator_mgr = Arc::new(TranslatorManager::new(
        translator,
        TranslationProviderConfig::Mock {
            prefix: "[ja] ".to_owned(),
        },
    ));
    let sink = Arc::new(CollectingSubtitleSink::new());
    let resampler_factory = AudioPreprocessor::resampler_factory();

    let mut pipeline = PipelineService::new(
        PipelineConfig::new(
            LanguageCode::new("en").unwrap(),
            LanguageCode::new("ja").unwrap(),
        ),
        stt.clone(),
        translator_mgr,
        sink,
        resampler_factory,
    );

    let merged = MergedGlossary::new(BTreeMap::from([
        ("M W D".to_owned(), "マイクロワープドライブ".to_owned()),
        ("Tackle".to_owned(), "タックル".to_owned()),
    ]));
    pipeline
        .set_glossary(merged.clone())
        .await
        .expect("set_glossary");

    // Verify STT engine received raw hotword keys verbatim with ModifiedBeamSearch
    {
        let updates = stt.hotword_updates.lock().expect("lock");
        assert_eq!(updates.len(), 1);
        assert_eq!(
            updates[0].decoding_method,
            SttDecodingMethod::ModifiedBeamSearch
        );
        assert_eq!(
            updates[0].hotwords,
            vec!["M W D".to_owned(), "Tackle".to_owned()]
        );
        drop(updates);
    }

    // Drive an audio frame through the pipeline and verify TranslationRequest.context.glossary
    let events = vec![
        AudioInputEvent::SourceConnected {
            conn_id: 1,
            source: "mumble".to_owned(),
            plugin_version: "0.1.0".to_owned(),
        },
        AudioInputEvent::AudioFrame {
            conn_id: 1,
            chunk: AudioChunk {
                speaker_key: SpeakerKey::new("mumble", 5),
                seq: 0,
                sample_rate: 16_000,
                channels: 1,
                is_local_user: false,
                samples: vec![0.2; 320],
            },
        },
    ];
    let (_pipeline, result) = run_with_events(pipeline, events).await;
    result.expect("run");

    let reqs = captured_requests.lock().expect("lock");
    assert_eq!(reqs.len(), 1);
    assert_eq!(&reqs[0].context.glossary, merged.terms());
    drop(reqs);
}

#[tokio::test]
async fn pipeline_suppresses_stale_translations_after_source_reset_and_reports_task_errors() {
    // 1. Stale translation suppression across SourceReset (epoch increment)
    let stt = Arc::new(MockSttEngine::new(0.01, 1));
    let translator_mgr = Arc::new(TranslatorManager::new(
        Arc::new(DelayedFailingOrTaggedTranslator {
            delay: Duration::from_millis(40),
            should_fail: false,
        }),
        TranslationProviderConfig::Mock {
            prefix: "[ja] ".to_owned(),
        },
    ));
    let sink = Arc::new(CollectingSubtitleSink::new());
    let mut pipeline = PipelineService::new(
        PipelineConfig::new(
            LanguageCode::new("en").unwrap(),
            LanguageCode::new("ja").unwrap(),
        ),
        stt,
        translator_mgr,
        sink.clone(),
        AudioPreprocessor::resampler_factory(),
    );

    let (tx, rx) = mpsc::channel(16);
    tx.send(AudioInputEvent::SourceConnected {
        conn_id: 1,
        source: "mumble".to_owned(),
        plugin_version: "0.1.0".to_owned(),
    })
    .await
    .unwrap();
    tx.send(AudioInputEvent::AudioFrame {
        conn_id: 1,
        chunk: AudioChunk {
            speaker_key: SpeakerKey::new("mumble", 1),
            seq: 0,
            sample_rate: 16_000,
            channels: 1,
            is_local_user: false,
            samples: vec![0.2; 320],
        },
    })
    .await
    .unwrap();
    // Immediately send SourceReset before the 40ms translation completes
    tx.send(AudioInputEvent::SourceReset {
        conn_id: 1,
        source: "mumble".to_owned(),
    })
    .await
    .unwrap();
    drop(tx);

    pipeline.run(rx).await.expect("pipeline finishes cleanly");

    let entries = sink.entries().await;
    // Phase B FinalPendingTranslation happened before SourceReset, but Phase C Translated MUST be
    // suppressed because the source epoch incremented!
    assert!(
        entries.iter().all(|e| e.stage != SubtitleStage::Translated),
        "stale post-reset translation must not be emitted"
    );

    // 2. A failing translation task during run() is reported per utterance, not propagated
    let stt_err = Arc::new(MockSttEngine::new(0.01, 1));
    let failing_mgr = Arc::new(TranslatorManager::new(
        Arc::new(DelayedFailingOrTaggedTranslator {
            delay: Duration::ZERO,
            should_fail: true,
        }),
        TranslationProviderConfig::Mock {
            prefix: String::new(),
        },
    ));
    let sink_err = Arc::new(CollectingSubtitleSink::new());
    let mut failing_pipeline = PipelineService::new(
        PipelineConfig::new(
            LanguageCode::new("en").unwrap(),
            LanguageCode::new("ja").unwrap(),
        ),
        stt_err,
        failing_mgr,
        sink_err.clone(),
        AudioPreprocessor::resampler_factory(),
    );

    let (tx2, rx2) = mpsc::channel(16);
    tx2.send(AudioInputEvent::SourceConnected {
        conn_id: 1,
        source: "mumble".to_owned(),
        plugin_version: "0.1.0".to_owned(),
    })
    .await
    .unwrap();
    tx2.send(AudioInputEvent::AudioFrame {
        conn_id: 1,
        chunk: AudioChunk {
            speaker_key: SpeakerKey::new("mumble", 1),
            seq: 0,
            sample_rate: 16_000,
            channels: 1,
            is_local_user: false,
            samples: vec![0.2; 320],
        },
    })
    .await
    .unwrap();
    // Keep tx2 alive briefly so try_join_next in the event loop observes the task error
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(30)).await;
        drop(tx2);
    });

    failing_pipeline
        .run(rx2)
        .await
        .expect("a translation failure must not end the pipeline");
    let failed: Vec<_> = sink_err
        .entries()
        .await
        .into_iter()
        .filter(|e| e.stage == SubtitleStage::TranslationFailed)
        .collect();
    assert_eq!(
        failed.len(),
        1,
        "the failed utterance is reported to the UI"
    );
    assert_eq!(
        failed[0].failure_reason.as_deref(),
        Some("translation provider error")
    );
    assert_eq!(failing_pipeline.stats().translation_failures, 1);
}

fn speaker() -> SpeakerKey {
    SpeakerKey::new("mumble", 1)
}

fn connected(conn_id: u64) -> AudioInputEvent {
    AudioInputEvent::SourceConnected {
        conn_id,
        source: "mumble".to_owned(),
        plugin_version: "0.1.0".to_owned(),
    }
}

/// 20 ms of a 440 Hz sine at 48 kHz mono, loud enough for `MockSttEngine` to treat as speech.
fn sine_frame(conn_id: u64, seq: u32) -> AudioInputEvent {
    let samples = (0..960_u16)
        .map(|i| 0.3 * (2.0 * std::f32::consts::PI * 440.0 * f32::from(i) / 48_000.0).sin())
        .collect();
    AudioInputEvent::AudioFrame {
        conn_id,
        chunk: AudioChunk {
            speaker_key: speaker(),
            seq,
            sample_rate: 48_000,
            channels: 1,
            is_local_user: false,
            samples,
        },
    }
}

fn pipeline_with(
    stt: Arc<dyn kotoha_core::domain::SttEngine>,
    translator: Arc<dyn kotoha_core::domain::Translator>,
    sink: Arc<dyn kotoha_core::domain::SubtitleSink>,
) -> PipelineService {
    PipelineService::new(
        PipelineConfig::new(
            LanguageCode::new("en").unwrap(),
            LanguageCode::new("ja").unwrap(),
        ),
        stt,
        Arc::new(TranslatorManager::new(
            translator,
            TranslationProviderConfig::Mock {
                prefix: String::new(),
            },
        )),
        sink,
        AudioPreprocessor::resampler_factory(),
    )
}

/// Feeds `events` through `run()` on a spawned task and returns the pipeline and its result.
async fn run_with_events(
    mut pipeline: PipelineService,
    events: Vec<AudioInputEvent>,
) -> (PipelineService, Result<(), CoreError>) {
    let (tx, rx) = mpsc::channel(16);
    let task = tokio::spawn(async move {
        let result = pipeline.run(rx).await;
        (pipeline, result)
    });
    for (i, event) in events.into_iter().enumerate() {
        assert!(
            tx.send(event).await.is_ok(),
            "pipeline stopped receiving at event {i}"
        );
    }
    drop(tx);
    task.await.expect("pipeline task")
}

#[tokio::test]
async fn pipeline_keeps_streaming_stt_subtitles_when_every_translation_fails() {
    let sink = Arc::new(CollectingSubtitleSink::new());
    // 100 finals arrive in one burst; a queue that holds them all keeps every one translatable
    // (overflow skipping is covered by `slow_translator_keeps_pending_bounded_...`).
    let pipeline = pipeline_with_config(
        Arc::new(MockSttEngine::new(0.005, 2)),
        Arc::new(ScriptedTranslator::new(TranslatorScript::AlwaysFail)),
        sink.clone(),
        |c| c.max_pending_translations = 100,
    );

    let mut events = vec![connected(1)];
    events.extend((0..200).map(|seq| sine_frame(1, seq)));
    let (pipeline, result) = run_with_events(pipeline, events).await;
    result.expect("run() returns Ok once the channel closes");

    let entries = sink.entries().await;
    let count = |stage| entries.iter().filter(|e| e.stage == stage).count();
    assert_eq!(count(SubtitleStage::Interim), 100);
    assert_eq!(count(SubtitleStage::FinalPendingTranslation), 100);
    assert_eq!(count(SubtitleStage::Translated), 0);
    assert_eq!(count(SubtitleStage::TranslationFailed), 100);

    for final_entry in entries
        .iter()
        .filter(|e| e.stage == SubtitleStage::FinalPendingTranslation)
    {
        let failed = entries
            .iter()
            .find(|e| {
                e.stage == SubtitleStage::TranslationFailed
                    && e.utterance_id == final_entry.utterance_id
            })
            .expect("every final utterance gets a TranslationFailed entry");
        assert_eq!(failed.src_text, final_entry.src_text);
        assert_eq!(failed.translated_text, None);
        let reason = failed.failure_reason.as_deref().expect("failure reason");
        assert_eq!(reason, "translation provider error");
        assert!(
            !reason.contains("secret-detail"),
            "raw provider messages must not reach the UI"
        );
    }

    let stats = pipeline.stats();
    assert_eq!(stats.translation_failures, 100);
    assert_eq!(stats.task_panics, 0);
    assert_eq!(stats.dropped_chunks, 0);
}

#[tokio::test]
async fn pipeline_records_only_successful_turns_in_context_window() {
    let translator = Arc::new(ScriptedTranslator::new(TranslatorScript::FailOddUtterances));
    let captured = Arc::clone(&translator.captured_requests);
    let sink = Arc::new(CollectingSubtitleSink::new());
    let mut pipeline = pipeline_with(
        Arc::new(MockSttEngine::new(0.005, 2)),
        translator,
        sink.clone(),
    );
    let stats = pipeline.stats_handle();

    let (tx, rx) = mpsc::channel(16);
    let task = tokio::spawn(async move { pipeline.run(rx).await });
    tx.send(connected(1)).await.unwrap();
    // 10 utterances of 2 frames each; settle each translation before the next utterance so each
    // request's context snapshot is deterministic.
    for utterance in 0..10_u32 {
        tx.send(sine_frame(1, utterance * 2)).await.unwrap();
        tx.send(sine_frame(1, utterance * 2 + 1)).await.unwrap();
        wait_for_phase_c(&sink, usize::try_from(utterance).unwrap() + 1).await;
    }
    drop(tx);
    task.await.expect("join").expect("run");

    let entries = sink.entries().await;
    let translated: Vec<u64> = entries
        .iter()
        .filter(|e| e.stage == SubtitleStage::Translated)
        .map(|e| e.utterance_id.0)
        .collect();
    let failed: Vec<u64> = entries
        .iter()
        .filter(|e| e.stage == SubtitleStage::TranslationFailed)
        .map(|e| e.utterance_id.0)
        .collect();
    assert_eq!(translated, vec![2, 4, 6, 8, 10]);
    assert_eq!(failed, vec![1, 3, 5, 7, 9]);

    let requests = captured.lock().expect("lock").clone();
    assert_eq!(requests.len(), 10);
    for req in &requests {
        let successes_before = usize::try_from((req.utterance_id.0 - 1) / 2).unwrap();
        assert_eq!(
            req.context.recent_history.len(),
            successes_before,
            "utterance {:?} must only see successful turns",
            req.utterance_id
        );
    }
    let last = requests.last().expect("last request");
    assert!(last
        .context
        .recent_history
        .iter()
        .all(|turn| turn.translated_text.starts_with("[ja] ")));
    assert_eq!(stats.snapshot().translation_failures, 5);
}

#[tokio::test]
async fn pipeline_recreates_speaker_stream_after_stt_error() {
    let stt = Arc::new(FlakySttEngine::new(MockSttEngine::new(0.005, 2), 3, 1));
    let streams_created = Arc::clone(&stt.streams_created);
    let sink = Arc::new(CollectingSubtitleSink::new());
    let pipeline = pipeline_with(
        stt,
        Arc::new(MockTranslator::new("mock", "[ja] ")),
        sink.clone(),
    );

    let mut events = vec![connected(1)];
    events.extend((0..10).map(|seq| sine_frame(1, seq)));
    let (pipeline, result) = run_with_events(pipeline, events).await;
    result.expect("an STT error must not end the pipeline");

    // Stream A: frames 0-1 (one final), frame 2 fails. Stream B: frames 3-9 (three finals plus
    // the trailing interim of frame 9, finalized by the shutdown flush).
    assert_eq!(streams_created.load(AtomicOrdering::SeqCst), 2);
    let entries = sink.entries().await;
    let finals = entries
        .iter()
        .filter(|e| e.stage == SubtitleStage::FinalPendingTranslation)
        .count();
    let translated = entries
        .iter()
        .filter(|e| e.stage == SubtitleStage::Translated)
        .count();
    assert_eq!(finals, 5);
    assert_eq!(translated, 5);

    let stats = pipeline.stats();
    assert_eq!(stats.stt_errors, 1);
    assert_eq!(stats.stt_stream_resets, 1);
    assert_eq!(stats.dropped_chunks, 1);
    assert_eq!(
        stats.synthesized_finals, 0,
        "the shutdown flush finalized normally"
    );
    assert_eq!(
        pipeline.active_stream_count(),
        0,
        "workers stop when run() returns"
    );
}

#[tokio::test]
async fn pipeline_keeps_running_when_subtitle_sink_fails() {
    let sink = Arc::new(FailingSubtitleSink::default());
    let pipeline = pipeline_with(
        Arc::new(MockSttEngine::new(0.005, 2)),
        Arc::new(MockTranslator::new("mock", "[ja] ")),
        sink.clone(),
    );

    let mut events = vec![connected(1)];
    events.extend((0..10).map(|seq| sine_frame(1, seq)));
    events.push(AudioInputEvent::SourceReset {
        conn_id: 1,
        source: "mumble".to_owned(),
    });
    events.push(connected(2));
    events.extend((10..20).map(|seq| sine_frame(2, seq)));
    let (pipeline, result) = run_with_events(pipeline, events).await;
    result.expect("sink errors must not end the pipeline");

    let emits = sink.emit_attempts.load(AtomicOrdering::SeqCst);
    let clears = sink.clear_attempts.load(AtomicOrdering::SeqCst);
    // The second half (after the reset) always emits 5 Interim + 5 Final; the first half may be
    // discarded by the reset before its worker has processed it.
    assert!(emits >= 10, "emit attempts: {emits}");
    assert_eq!(clears, 1);
    assert_eq!(
        pipeline.stats().sink_errors,
        u64::try_from(emits + clears).unwrap()
    );
}

#[tokio::test]
async fn pipeline_keeps_running_when_translator_panics() {
    let sink = Arc::new(CollectingSubtitleSink::new());
    let pipeline = pipeline_with(
        Arc::new(MockSttEngine::new(0.005, 2)),
        Arc::new(ScriptedTranslator::new(
            TranslatorScript::PanicOnOddUtterances,
        )),
        sink.clone(),
    );

    let mut events = vec![connected(1)];
    events.extend((0..20).map(|seq| sine_frame(1, seq)));
    let (pipeline, result) = run_with_events(pipeline, events).await;
    result.expect("a panicking translator must not end the pipeline");

    let entries = sink.entries().await;
    let mut translated: Vec<u64> = entries
        .iter()
        .filter(|e| e.stage == SubtitleStage::Translated)
        .map(|e| e.utterance_id.0)
        .collect();
    translated.sort_unstable();
    let mut failed: Vec<_> = entries
        .iter()
        .filter(|e| e.stage == SubtitleStage::TranslationFailed)
        .map(|e| (e.utterance_id.0, e.failure_reason.clone()))
        .collect();
    failed.sort_unstable();
    assert_eq!(translated, vec![2, 4, 6, 8, 10]);
    assert_eq!(
        failed,
        [1, 3, 5, 7, 9]
            .into_iter()
            .map(|id| (id, Some("translation engine crashed".to_owned())))
            .collect::<Vec<_>>()
    );

    let stats = pipeline.stats();
    assert_eq!(stats.task_panics, 5);
    assert_eq!(stats.translation_failures, 5);
}

/// Fails every even-numbered chunk, otherwise delegates to the real resampler.
struct FlakyResampler(StreamResampler);

impl Resampler for FlakyResampler {
    fn process(&mut self, chunk: &AudioChunk) -> Result<Vec<f32>, CoreError> {
        if chunk.seq.is_multiple_of(2) {
            Err(CoreError::InvalidAudio("simulated bad chunk".to_owned()))
        } else {
            self.0.process_chunk(chunk)
        }
    }
}

#[tokio::test]
async fn pipeline_drops_chunk_when_resample_fails() {
    let sink = Arc::new(CollectingSubtitleSink::new());
    let mut pipeline = PipelineService::new(
        PipelineConfig::new(
            LanguageCode::new("en").unwrap(),
            LanguageCode::new("ja").unwrap(),
        ),
        Arc::new(MockSttEngine::new(0.005, 2)),
        Arc::new(TranslatorManager::new(
            Arc::new(MockTranslator::new("mock", "[ja] ")),
            TranslationProviderConfig::Mock {
                prefix: "[ja] ".to_owned(),
            },
        )),
        sink.clone(),
        Arc::new(|| Box::new(FlakyResampler(StreamResampler::new()))),
    );
    let stats = pipeline.stats_handle();

    let (tx, rx) = mpsc::channel(16);
    let task = tokio::spawn(async move { pipeline.run(rx).await });
    tx.send(connected(1)).await.unwrap();
    for seq in 0..8 {
        tx.send(sine_frame(1, seq)).await.unwrap();
    }
    drop(tx);
    task.await.expect("join").expect("run");

    assert_eq!(stats.snapshot().dropped_chunks, 4);
    let finals = sink
        .entries()
        .await
        .iter()
        .filter(|e| e.stage == SubtitleStage::FinalPendingTranslation)
        .count();
    assert_eq!(finals, 2, "the 4 surviving chunks still form 2 utterances");
}

// ---------------------------------------------------------------------------------------------
// Execution model (#27): per-speaker workers, bounded deadline-aware translation, idle timeout.
// ---------------------------------------------------------------------------------------------

/// Waits until `count` utterances have reached Phase C (Translated or `TranslationFailed`).
async fn wait_for_phase_c(sink: &CollectingSubtitleSink, count: usize) {
    tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            let done = sink
                .entries()
                .await
                .iter()
                .filter(|e| {
                    matches!(
                        e.stage,
                        SubtitleStage::Translated | SubtitleStage::TranslationFailed
                    )
                })
                .count();
            if done >= count {
                return;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("phase C entries");
}

fn pipeline_with_config(
    stt: Arc<dyn kotoha_core::domain::SttEngine>,
    translator: Arc<dyn kotoha_core::domain::Translator>,
    sink: Arc<dyn kotoha_core::domain::SubtitleSink>,
    configure: impl FnOnce(&mut PipelineConfig),
) -> PipelineService {
    let mut config = PipelineConfig::new(
        LanguageCode::new("en").unwrap(),
        LanguageCode::new("ja").unwrap(),
    );
    configure(&mut config);
    PipelineService::new(
        config,
        stt,
        Arc::new(TranslatorManager::new(
            translator,
            TranslationProviderConfig::Mock {
                prefix: String::new(),
            },
        )),
        sink,
        AudioPreprocessor::resampler_factory(),
    )
}

/// 20 ms of 440 Hz sine at 48 kHz mono for `user_id`.
fn speech_frame(conn_id: u64, user_id: u32, seq: u32) -> AudioInputEvent {
    let AudioInputEvent::AudioFrame { chunk, .. } = sine_frame(conn_id, seq) else {
        unreachable!("sine_frame builds an AudioFrame");
    };
    AudioInputEvent::AudioFrame {
        conn_id,
        chunk: AudioChunk {
            speaker_key: SpeakerKey::new("mumble", user_id),
            ..chunk
        },
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn three_simultaneous_speakers_decode_in_parallel() {
    // Structural check instead of wall-clock latency: every speaker's first `accept_audio` waits
    // until all three speakers are inside `accept_audio` at the same time. Only per-speaker
    // workers can get there; a serial pipeline times out the rendezvous and fails the test.
    const SPEAKERS: u32 = 3;
    const FRAMES: u32 = 5;
    let stt = Arc::new(RendezvousSttEngine::new(
        // Never finalize: every chunk yields exactly one Interim card.
        MockSttEngine::new(0.005, 1_000_000),
        SPEAKERS as usize,
        Duration::from_secs(10),
    ));
    let timed_out = Arc::clone(&stt.rendezvous_timed_out);
    let peak_in_flight = Arc::clone(&stt.peak_in_flight);
    let sink = Arc::new(CollectingSubtitleSink::new());
    let mut pipeline = pipeline_with(
        stt,
        Arc::new(MockTranslator::new("mock", "[ja] ")),
        sink.clone(),
    );
    let (tx, rx) = mpsc::channel(64);
    let task = tokio::spawn(async move { pipeline.run(rx).await });
    tx.send(connected(1)).await.unwrap();
    for seq in 0..FRAMES {
        for user in 1..=SPEAKERS {
            tx.send(speech_frame(1, user, seq)).await.unwrap();
        }
    }
    drop(tx);
    task.await.expect("join").expect("run");

    assert!(
        !timed_out.load(AtomicOrdering::SeqCst),
        "the speakers' STT calls never overlapped (decoding is serial)"
    );
    let peak = peak_in_flight.load(AtomicOrdering::SeqCst);
    assert!(
        peak >= 2,
        "peak concurrent accept_audio calls across speakers: {peak}"
    );
    let entries = sink.entries().await;
    for user in 1..=SPEAKERS {
        let interims = entries
            .iter()
            .filter(|e| e.speaker_key.user_id == user && e.stage == SubtitleStage::Interim)
            .count();
        assert_eq!(
            interims, FRAMES as usize,
            "speaker {user}: one card per chunk"
        );
    }
}

#[tokio::test(start_paused = true)]
async fn slow_translator_keeps_pending_bounded_and_skips_late_finals() {
    let translator = Arc::new(DelayByUtteranceTranslator::new(|_| Duration::from_secs(5)));
    let peak_in_flight = Arc::clone(&translator.peak_in_flight);
    let sink = Arc::new(CollectingSubtitleSink::new());
    let pipeline = pipeline_with_config(
        Arc::new(MockSttEngine::new(0.005, 1)),
        translator,
        sink.clone(),
        |c| {
            c.max_concurrent_translations = 2;
            c.max_pending_translations = 4;
            c.translation_deadline = Duration::from_secs(6);
        },
    );
    let stats = pipeline.stats_handle();
    let started = tokio::time::Instant::now();

    let mut events = vec![connected(1)];
    events.extend((0..20).map(|seq| sine_frame(1, seq)));
    let (_pipeline, result) = run_with_events(pipeline, events).await;
    result.expect("run");
    let elapsed = started.elapsed();

    let entries = sink.entries().await;
    let finals: Vec<u64> = entries
        .iter()
        .filter(|e| e.stage == SubtitleStage::FinalPendingTranslation)
        .map(|e| e.utterance_id.0)
        .collect();
    assert_eq!(finals.len(), 20);
    let mut translated: Vec<u64> = entries
        .iter()
        .filter(|e| e.stage == SubtitleStage::Translated)
        .map(|e| e.utterance_id.0)
        .collect();
    translated.sort_unstable();
    assert_eq!(
        translated,
        vec![1, 2],
        "only the first two fit in the deadline"
    );
    for id in &finals {
        let phase_c: Vec<_> = entries
            .iter()
            .filter(|e| {
                e.utterance_id.0 == *id
                    && matches!(
                        e.stage,
                        SubtitleStage::Translated | SubtitleStage::TranslationFailed
                    )
            })
            .collect();
        assert_eq!(phase_c.len(), 1, "utterance {id} resolves exactly once");
        if phase_c[0].stage == SubtitleStage::TranslationFailed {
            assert_eq!(
                phase_c[0].failure_reason.as_deref(),
                Some(TRANSLATION_SKIPPED_REASON)
            );
        }
    }

    let snapshot = stats.snapshot();
    println!(
        "slow translator: peak_pending={} peak_in_flight={} skipped={} elapsed={elapsed:?}",
        snapshot.peak_pending_translations,
        peak_in_flight.load(AtomicOrdering::SeqCst),
        snapshot.translations_skipped
    );
    assert!(snapshot.peak_pending_translations <= 4 + 2);
    assert!(peak_in_flight.load(AtomicOrdering::SeqCst) <= 2);
    assert_eq!(snapshot.translations_skipped, 18);
    assert_eq!(snapshot.translation_failures, 0);
    assert_eq!(snapshot.pending_translations, 0);
    assert!(
        elapsed <= Duration::from_millis(6_500),
        "every final resolves within the deadline, took {elapsed:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn idle_speaker_mid_utterance_gets_final_card() {
    // `ForgetOnFlush` models an engine that loses the open hypothesis on flush; the pipeline must
    // still finalize the card from the last interim text.
    let stt = Arc::new(ScriptedSttEngine::new(
        MockSttEngine::new(0.005, 4),
        SttScript::ForgetOnFlush,
    ));
    let streams_created = Arc::clone(&stt.streams_created);
    let sink = Arc::new(CollectingSubtitleSink::new());
    let mut pipeline = pipeline_with_config(
        stt,
        Arc::new(MockTranslator::new("mock", "[ja] ")),
        sink.clone(),
        |c| c.speaker_idle_timeout = Duration::from_secs(2),
    );
    let stats = pipeline.stats_handle();
    let (tx, rx) = mpsc::channel(16);
    let task = tokio::spawn(async move { pipeline.run(rx).await });

    tx.send(connected(1)).await.unwrap();
    tx.send(sine_frame(1, 0)).await.unwrap();
    // No TalkingState / UserRemoved: the speaker just goes silent mid-utterance.
    tokio::time::sleep(Duration::from_secs(3)).await;
    wait_for_phase_c(&sink, 1).await;

    let entries = sink.entries().await;
    let stages: Vec<_> = entries
        .iter()
        .map(|e| (e.utterance_id.0, e.stage))
        .collect();
    assert_eq!(
        stages,
        vec![
            (1, SubtitleStage::Interim),
            (1, SubtitleStage::FinalPendingTranslation),
            (1, SubtitleStage::Translated),
        ]
    );
    assert_eq!(entries[1].src_text, entries[0].src_text);
    let snapshot = stats.snapshot();
    assert_eq!(snapshot.idle_flushes, 1);
    assert_eq!(snapshot.synthesized_finals, 1);
    assert_eq!(snapshot.active_speaker_workers, 0, "the idle worker exited");

    // The speaker comes back: a fresh worker and stream take over.
    tx.send(sine_frame(1, 1)).await.unwrap();
    drop(tx);
    task.await.expect("join").expect("run");
    assert_eq!(streams_created.load(AtomicOrdering::SeqCst), 2);
}

#[tokio::test]
async fn panicking_stt_stream_does_not_end_run() {
    // Call 4 is frame 3, which would finalize utterance 2 (opened by frame 2).
    let stt = Arc::new(ScriptedSttEngine::new(
        MockSttEngine::new(0.005, 2),
        SttScript::PanicOnCall(4),
    ));
    let streams_created = Arc::clone(&stt.streams_created);
    let sink = Arc::new(CollectingSubtitleSink::new());
    let pipeline = pipeline_with(
        stt,
        Arc::new(MockTranslator::new("mock", "[ja] ")),
        sink.clone(),
    );

    let mut events = vec![connected(1)];
    events.extend((0..10).map(|seq| sine_frame(1, seq)));
    let (pipeline, result) = run_with_events(pipeline, events).await;
    result.expect("an STT panic must not end run()");

    let entries = sink.entries().await;
    let mut interim_ids: Vec<u64> = entries
        .iter()
        .filter(|e| e.stage == SubtitleStage::Interim)
        .map(|e| e.utterance_id.0)
        .collect();
    interim_ids.dedup();
    let final_ids: Vec<u64> = entries
        .iter()
        .filter(|e| e.stage == SubtitleStage::FinalPendingTranslation)
        .map(|e| e.utterance_id.0)
        .collect();
    assert_eq!(final_ids, vec![1, 2, 3, 4, 5]);
    assert_eq!(
        interim_ids, final_ids,
        "no Interim card is left without a final"
    );
    let translated = entries
        .iter()
        .filter(|e| e.stage == SubtitleStage::Translated)
        .count();
    assert_eq!(translated, 5);

    let stats = pipeline.stats();
    assert_eq!(stats.task_panics, 1);
    assert_eq!(stats.stt_stream_resets, 1);
    assert_eq!(stats.synthesized_finals, 1);
    assert_eq!(streams_created.load(AtomicOrdering::SeqCst), 2);
}

#[tokio::test(start_paused = true)]
async fn context_window_follows_finalization_order_and_request_utterance_ids() {
    // Utterances 1, 3 and 5 are slow, so translations complete out of order.
    let translator = Arc::new(DelayByUtteranceTranslator::new(|id| match id {
        1 => Duration::from_millis(300),
        3 => Duration::from_millis(200),
        5 => Duration::from_millis(100),
        _ => Duration::from_millis(10),
    }));
    let captured = Arc::clone(&translator.captured_requests);
    let sink = Arc::new(CollectingSubtitleSink::new());
    let mut pipeline = pipeline_with_config(
        Arc::new(MockSttEngine::new(0.005, 1)),
        translator,
        sink.clone(),
        |c| c.max_concurrent_translations = 4,
    );
    let (tx, rx) = mpsc::channel(16);
    let task = tokio::spawn(async move { pipeline.run(rx).await });
    tx.send(connected(1)).await.unwrap();
    for seq in 0..6 {
        // One speaker per utterance so that every turn has a distinct text and speaker name.
        tx.send(speech_frame(1, seq + 1, seq)).await.unwrap();
    }
    wait_for_phase_c(&sink, 6).await;
    tx.send(speech_frame(1, 7, 6)).await.unwrap();
    drop(tx);
    task.await.expect("join").expect("run");

    let entries = sink.entries().await;
    let completion_order: Vec<u64> = entries
        .iter()
        .filter(|e| e.stage == SubtitleStage::Translated)
        .map(|e| e.utterance_id.0)
        .collect();
    assert_ne!(
        completion_order[..6],
        [1, 2, 3, 4, 5, 6],
        "the scenario must complete translations out of order"
    );
    let mut sorted = completion_order;
    sorted.sort_unstable();
    assert_eq!(
        sorted,
        vec![1, 2, 3, 4, 5, 6, 7],
        "Translated uses the request's utterance id, not the adapter's"
    );

    let final_texts: Vec<String> = entries
        .iter()
        .filter(|e| e.stage == SubtitleStage::FinalPendingTranslation)
        .take(6)
        .map(|e| e.src_text.clone())
        .collect();
    let distinct: std::collections::HashSet<_> = final_texts.iter().collect();
    assert_eq!(distinct.len(), 6, "turns must be distinguishable");
    let requests = captured.lock().unwrap().clone();
    let last = requests
        .iter()
        .find(|r| r.utterance_id == UtteranceId(7))
        .expect("request for utterance 7");
    let history: Vec<String> = last
        .context
        .recent_history
        .iter()
        .map(|turn| turn.original_text.clone())
        .collect();
    assert_eq!(
        history, final_texts,
        "context order equals finalization order"
    );
}

#[tokio::test(start_paused = true)]
async fn failing_create_stream_backs_off() {
    let stt = Arc::new(UnavailableSttEngine::default());
    let attempts = Arc::clone(&stt.attempts);
    let sink = Arc::new(CollectingSubtitleSink::new());
    let mut pipeline = pipeline_with(
        stt,
        Arc::new(MockTranslator::new("mock", "[ja] ")),
        sink.clone(),
    );
    let stats = pipeline.stats_handle();
    let (tx, rx) = mpsc::channel(16);
    let task = tokio::spawn(async move { pipeline.run(rx).await });
    tx.send(connected(1)).await.unwrap();
    // 1 s of audio at 20 ms per frame.
    for seq in 0..50 {
        tx.send(sine_frame(1, seq)).await.unwrap();
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    drop(tx);
    task.await.expect("join").expect("run");

    // Back-off 100 + 200 + 400 ms allows at most ~4 attempts within 1 s instead of 50.
    let attempts = attempts.load(AtomicOrdering::SeqCst);
    assert!(
        (2..=5).contains(&attempts),
        "create_stream attempts: {attempts}"
    );
    let snapshot = stats.snapshot();
    assert_eq!(snapshot.dropped_chunks, 50);
    assert_eq!(snapshot.stt_errors, u64::try_from(attempts).unwrap());
    assert!(sink.entries().await.is_empty());
}

// ---------------------------------------------------------------------------------------------
// Follow-ups from the execution model review (#57).
// ---------------------------------------------------------------------------------------------

/// Polls (every 1 ms of tokio time, for at most 30 s) until `done` returns `true`.
async fn wait_until(mut done: impl FnMut() -> bool) {
    tokio::time::timeout(Duration::from_secs(30), async {
        while !done() {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    })
    .await
    .expect("condition reached in time");
}

/// 20 ms of 440 Hz sine at 48 kHz mono for user 1 of `source`.
fn source_frame(conn_id: u64, source: &str, seq: u32) -> AudioInputEvent {
    let AudioInputEvent::AudioFrame { chunk, .. } = sine_frame(conn_id, seq) else {
        unreachable!("sine_frame builds an AudioFrame");
    };
    AudioInputEvent::AudioFrame {
        conn_id,
        chunk: AudioChunk {
            speaker_key: SpeakerKey::new(source, 1),
            ..chunk
        },
    }
}

#[tokio::test(start_paused = true)]
async fn source_reset_while_translating_suppresses_the_stale_translation() {
    let translator = Arc::new(DelayByUtteranceTranslator::new(|_| {
        Duration::from_millis(200)
    }));
    let captured = Arc::clone(&translator.captured_requests);
    let sink = Arc::new(CollectingSubtitleSink::new());
    let mut pipeline = pipeline_with_config(
        Arc::new(MockSttEngine::new(0.005, 1)),
        translator,
        sink.clone(),
        |_| {},
    );
    let stats = pipeline.stats_handle();
    let (tx, rx) = mpsc::channel(16);
    let task = tokio::spawn(async move { pipeline.run(rx).await });

    tx.send(connected(1)).await.unwrap();
    tx.send(sine_frame(1, 0)).await.unwrap();
    // The final card is out and its translation is running: the worker has already published,
    // so only the epoch check in `finish_job` can drop the late result.
    tokio::time::timeout(Duration::from_secs(30), async {
        while !sink
            .entries()
            .await
            .iter()
            .any(|e| e.stage == SubtitleStage::FinalPendingTranslation)
        {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    })
    .await
    .expect("final card emitted");
    wait_until(|| captured.lock().unwrap().len() == 1).await;

    tx.send(AudioInputEvent::SourceReset {
        conn_id: 1,
        source: "mumble".to_owned(),
    })
    .await
    .unwrap();
    // Let the 200 ms translation complete after the reset.
    tokio::time::sleep(Duration::from_millis(500)).await;
    drop(tx);
    task.await.expect("join").expect("run");

    assert_eq!(sink.cleared_sources().await, vec!["mumble".to_owned()]);
    let entries = sink.entries().await;
    assert!(
        entries.iter().all(|e| !matches!(
            e.stage,
            SubtitleStage::Translated | SubtitleStage::TranslationFailed
        )),
        "a translation finished after SourceReset must not reach the sink"
    );
    let snapshot = stats.snapshot();
    assert_eq!(snapshot.translations_skipped, 0);
    assert_eq!(snapshot.translation_failures, 0);
}

#[tokio::test]
async fn queued_final_is_skipped_at_its_deadline_while_every_slot_is_busy() {
    // Source "a" occupies the only translation slot: its translator call outlives the deadline
    // and its Phase C emit is then held until source "b" has been reported as skipped. "b" waits
    // in the queue the whole time, so only `expire_late` can resolve it at its deadline; without
    // it, "b" resolves only after the hold gives up (`released_by_timeout`).
    const DEADLINE: Duration = Duration::from_millis(300);
    let translator = Arc::new(DelayByUtteranceTranslator::new(|_| Duration::from_mins(1)));
    let captured = Arc::clone(&translator.captured_requests);
    let sink = Arc::new(HoldingSink::new("a", "b", Duration::from_secs(5)));
    let mut pipeline = pipeline_with_config(
        Arc::new(MockSttEngine::new(0.005, 1)),
        translator,
        sink.clone(),
        |c| {
            c.max_concurrent_translations = 1;
            c.translation_deadline = DEADLINE;
        },
    );
    let stats = pipeline.stats_handle();
    let (tx, rx) = mpsc::channel(16);
    let task = tokio::spawn(async move { pipeline.run(rx).await });

    for (conn_id, source) in [(1, "a"), (2, "b")] {
        tx.send(AudioInputEvent::SourceConnected {
            conn_id,
            source: source.to_owned(),
            plugin_version: "0.1.0".to_owned(),
        })
        .await
        .unwrap();
    }
    tx.send(source_frame(1, "a", 0)).await.unwrap();
    wait_until(|| captured.lock().unwrap().len() == 1).await;
    tx.send(source_frame(2, "b", 0)).await.unwrap();
    let poll_sink = Arc::clone(&sink);
    wait_until(|| {
        poll_sink.entries().iter().any(|(_, e)| {
            e.speaker_key.source == "a" && e.stage == SubtitleStage::TranslationFailed
        })
    })
    .await;
    drop(tx);
    tokio::time::timeout(Duration::from_secs(30), task)
        .await
        .expect("run() returns")
        .expect("join")
        .expect("run");

    assert!(
        !sink.released_by_timeout.load(AtomicOrdering::SeqCst),
        "the queued final was not resolved while the translation slot stayed busy"
    );
    let entries = sink.entries();
    let at = |source: &str, stage: SubtitleStage| {
        entries
            .iter()
            .find(|(_, e)| e.speaker_key.source == source && e.stage == stage)
            .map(|(at, e)| (*at, e.clone()))
            .expect("entry recorded")
    };
    let (b_final_at, _) = at("b", SubtitleStage::FinalPendingTranslation);
    let (b_failed_at, b_failed) = at("b", SubtitleStage::TranslationFailed);
    assert_eq!(
        b_failed.failure_reason.as_deref(),
        Some(TRANSLATION_SKIPPED_REASON)
    );
    assert!(
        b_failed_at.duration_since(b_final_at) >= DEADLINE,
        "a queued final must not be skipped before its deadline"
    );
    let requests = captured.lock().unwrap().clone();
    assert_eq!(
        requests.len(),
        1,
        "the queued final was skipped without calling the translator"
    );
    let snapshot = stats.snapshot();
    assert_eq!(snapshot.translations_skipped, 2);
    assert_eq!(snapshot.pending_translations, 0);
}

#[tokio::test]
async fn panicking_sink_emit_is_contained_and_the_utterance_still_translates() {
    let sink = Arc::new(PanicOnceSink::new(SubtitleStage::FinalPendingTranslation));
    let pipeline = pipeline_with(
        Arc::new(MockSttEngine::new(0.005, 2)),
        Arc::new(MockTranslator::new("mock", "[ja] ")),
        sink.clone(),
    );
    let mut events = vec![connected(1)];
    events.extend((0..10).map(|seq| sine_frame(1, seq)));
    let (pipeline, result) = run_with_events(pipeline, events).await;
    result.expect("a sink panic must not end run()");

    let entries = sink.entries();
    let ids = |stage: SubtitleStage| -> Vec<u64> {
        let mut ids: Vec<u64> = entries
            .iter()
            .filter(|e| e.stage == stage)
            .map(|e| e.utterance_id.0)
            .collect();
        ids.sort_unstable();
        ids.dedup();
        ids
    };
    assert_eq!(ids(SubtitleStage::Interim), vec![1, 2, 3, 4, 5]);
    // Utterance 1's final card was lost in the panic, but the worker kept going: the utterance
    // was still queued for translation and every later card arrived.
    assert_eq!(
        ids(SubtitleStage::FinalPendingTranslation),
        vec![2, 3, 4, 5]
    );
    assert_eq!(ids(SubtitleStage::Translated), vec![1, 2, 3, 4, 5]);

    let stats = pipeline.stats();
    assert_eq!(stats.task_panics, 1);
    assert_eq!(stats.sink_errors, 1);
    assert_eq!(
        stats.stt_stream_resets, 0,
        "a sink panic must not unwind the speaker worker"
    );
    assert_eq!(stats.synthesized_finals, 0);
}

#[tokio::test]
async fn hung_stt_call_does_not_block_run_from_returning() {
    let stt = Arc::new(HangingSttEngine::new());
    let entered = Arc::clone(&stt.entered);
    let sink = Arc::new(CollectingSubtitleSink::new());
    let mut pipeline = pipeline_with_config(
        Arc::clone(&stt) as Arc<dyn kotoha_core::domain::SttEngine>,
        Arc::new(MockTranslator::new("mock", "[ja] ")),
        sink,
        |c| c.shutdown_timeout = Duration::from_millis(200),
    );
    let stats = pipeline.stats_handle();
    let (tx, rx) = mpsc::channel(16);
    let task = tokio::spawn(async move { pipeline.run(rx).await });
    tx.send(connected(1)).await.unwrap();
    tx.send(sine_frame(1, 0)).await.unwrap();
    wait_until(|| entered.load(AtomicOrdering::SeqCst)).await;
    drop(tx);

    // Generous bound: without the shutdown timeout `run()` never returns while STT hangs.
    let outcome = tokio::time::timeout(Duration::from_secs(10), task).await;
    stt.release();
    outcome
        .expect("run() must return once shutdown_timeout expires")
        .expect("join")
        .expect("run");
    assert_eq!(stats.snapshot().active_speaker_workers, 0);
}

// ---------------------------------------------------------------------------------------------
// Shutdown timeout (#63): every final card still resolves when the drain is cut short.
// ---------------------------------------------------------------------------------------------

/// Collecting sink whose `Interim` emits take `interim_delay` (tokio time), so that a speaker's
/// drain takes a predictable amount of virtual time.
struct SlowInterimSink {
    inner: CollectingSubtitleSink,
    interim_delay: Duration,
}

#[async_trait::async_trait]
impl kotoha_core::domain::SubtitleSink for SlowInterimSink {
    async fn emit(&self, entry: kotoha_core::domain::SubtitleEntry) -> Result<(), CoreError> {
        if entry.stage == SubtitleStage::Interim {
            tokio::time::sleep(self.interim_delay).await;
        }
        self.inner.emit(entry).await
    }

    async fn clear_source(&self, source: &str) -> Result<(), CoreError> {
        self.inner.clear_source(source).await
    }
}

/// Asserts that every final card in `entries` has exactly one Phase C entry and returns how many
/// of them were skipped.
fn assert_every_final_resolves_once(entries: &[kotoha_core::domain::SubtitleEntry]) -> usize {
    let finals: Vec<u64> = entries
        .iter()
        .filter(|e| e.stage == SubtitleStage::FinalPendingTranslation)
        .map(|e| e.utterance_id.0)
        .collect();
    assert!(!finals.is_empty(), "the drain emitted at least one final");
    let mut skipped = 0;
    for id in &finals {
        let phase_c: Vec<_> = entries
            .iter()
            .filter(|e| {
                e.utterance_id.0 == *id
                    && matches!(
                        e.stage,
                        SubtitleStage::Translated | SubtitleStage::TranslationFailed
                    )
            })
            .collect();
        assert_eq!(
            phase_c.len(),
            1,
            "every final card must resolve exactly once, even when shutdown times out"
        );
        if phase_c[0].stage == SubtitleStage::TranslationFailed {
            assert_eq!(
                phase_c[0].failure_reason.as_deref(),
                Some(TRANSLATION_SKIPPED_REASON),
                "a final cut short by the shutdown timeout is reported as skipped"
            );
            skipped += 1;
        }
    }
    skipped
}

#[tokio::test(start_paused = true)]
async fn shutdown_timeout_resolves_an_in_flight_translation_within_its_deadline() {
    // The reviewer's reproduction of #63 in virtual time: the speaker's drain takes about 2 s
    // (20 interim cards x 100 ms), its last final is translated in 1.5 s and must resolve within
    // 2 s of being finalized, but `shutdown_timeout` (2.5 s, counted from the input close)
    // expires first. The final must still resolve instead of staying FinalPendingTranslation.
    let sink = Arc::new(SlowInterimSink {
        inner: CollectingSubtitleSink::new(),
        interim_delay: Duration::from_millis(100),
    });
    let pipeline = pipeline_with_config(
        // Never finalize on its own: only the shutdown flush produces the final.
        Arc::new(MockSttEngine::new(0.005, 1_000_000)),
        Arc::new(DelayByUtteranceTranslator::new(|_| {
            Duration::from_millis(1_500)
        })),
        sink.clone(),
        |c| {
            c.translation_deadline = Duration::from_secs(2);
            c.shutdown_timeout = Duration::from_millis(2_500);
        },
    );
    let stats = pipeline.stats_handle();
    let mut events = vec![connected(1)];
    events.extend((0..20).map(|seq| sine_frame(1, seq)));
    let (_pipeline, result) = run_with_events(pipeline, events).await;
    result.expect("run");

    let entries = sink.inner.entries().await;
    assert_eq!(
        entries
            .iter()
            .filter(|e| e.stage == SubtitleStage::Interim)
            .count(),
        20,
        "the worker drained every queued chunk before the timeout"
    );
    let skipped = assert_every_final_resolves_once(&entries);
    assert_eq!(skipped, 1, "the in-flight final was skipped at shutdown");
    let snapshot = stats.snapshot();
    assert_eq!(snapshot.shutdown_timeouts, 1);
    assert_eq!(snapshot.translations_skipped, 1);
    assert_eq!(snapshot.translation_failures, 0);
    assert_eq!(snapshot.pending_translations, 0);
}

#[tokio::test(start_paused = true)]
async fn shutdown_timeout_resolves_queued_and_hung_translations() {
    // A translator that never answers in time, with a deadline longer than the shutdown timeout:
    // one final is in flight and the others wait in the queue when the timeout fires. All of
    // them must resolve as skipped before `run()` returns.
    let sink = Arc::new(CollectingSubtitleSink::new());
    let pipeline = pipeline_with_config(
        Arc::new(MockSttEngine::new(0.005, 1)),
        Arc::new(DelayByUtteranceTranslator::new(|_| Duration::from_hours(1))),
        sink.clone(),
        |c| {
            c.max_concurrent_translations = 1;
            c.translation_deadline = Duration::from_mins(10);
            c.shutdown_timeout = Duration::from_secs(1);
        },
    );
    let stats = pipeline.stats_handle();
    let started = tokio::time::Instant::now();
    let mut events = vec![connected(1)];
    events.extend((0..3).map(|seq| sine_frame(1, seq)));
    let (_pipeline, result) = run_with_events(pipeline, events).await;
    result.expect("run");
    let elapsed = started.elapsed();

    let entries = sink.entries().await;
    let skipped = assert_every_final_resolves_once(&entries);
    assert_eq!(skipped, 3, "every final was skipped at shutdown");
    let snapshot = stats.snapshot();
    assert_eq!(snapshot.shutdown_timeouts, 1);
    assert_eq!(snapshot.translations_skipped, 3);
    assert_eq!(snapshot.pending_translations, 0);
    assert!(
        elapsed < Duration::from_secs(5),
        "run() must not wait for the translation deadline once shutdown times out"
    );
}

#[tokio::test(start_paused = true)]
async fn shutdown_timeout_does_not_revive_a_reset_source() {
    // The final of the reset source is still in flight when the shutdown timeout fires; the
    // skip report at shutdown must respect the epoch just like a normal translation result.
    let translator = Arc::new(DelayByUtteranceTranslator::new(|_| Duration::from_hours(1)));
    let captured = Arc::clone(&translator.captured_requests);
    let sink = Arc::new(CollectingSubtitleSink::new());
    let mut pipeline = pipeline_with_config(
        Arc::new(MockSttEngine::new(0.005, 1)),
        translator,
        sink.clone(),
        |c| {
            c.translation_deadline = Duration::from_mins(10);
            c.shutdown_timeout = Duration::from_secs(1);
        },
    );
    let stats = pipeline.stats_handle();
    let (tx, rx) = mpsc::channel(16);
    let task = tokio::spawn(async move { pipeline.run(rx).await });

    tx.send(connected(1)).await.unwrap();
    tx.send(sine_frame(1, 0)).await.unwrap();
    wait_until(|| captured.lock().unwrap().len() == 1).await;
    tx.send(AudioInputEvent::SourceReset {
        conn_id: 1,
        source: "mumble".to_owned(),
    })
    .await
    .unwrap();
    wait_until(|| stats.snapshot().active_speaker_workers == 0).await;
    drop(tx);
    task.await.expect("join").expect("run");

    assert_eq!(sink.cleared_sources().await, vec!["mumble".to_owned()]);
    let entries = sink.entries().await;
    assert!(
        entries.iter().all(|e| !matches!(
            e.stage,
            SubtitleStage::Translated | SubtitleStage::TranslationFailed
        )),
        "a shutdown timeout must not report a final of a reset source"
    );
    let snapshot = stats.snapshot();
    assert_eq!(snapshot.shutdown_timeouts, 1);
    assert_eq!(snapshot.translations_skipped, 0);
}

#[tokio::test(start_paused = true)]
async fn translation_finishing_as_shutdown_times_out_resolves_only_once() {
    // The translation and the shutdown timeout end at the same virtual instant: the translation
    // task emits Translated while the dispatcher, which polls its shutdown signal first, reports
    // the same job as skipped. Only one of the two may reach the sink.
    let sink = Arc::new(CollectingSubtitleSink::new());
    let pipeline = pipeline_with_config(
        Arc::new(MockSttEngine::new(0.005, 1)),
        Arc::new(DelayByUtteranceTranslator::new(|_| {
            Duration::from_millis(500)
        })),
        sink.clone(),
        |c| {
            c.translation_deadline = Duration::from_mins(10);
            c.shutdown_timeout = Duration::from_millis(500);
        },
    );
    let stats = pipeline.stats_handle();
    let (_pipeline, result) = run_with_events(pipeline, vec![connected(1), sine_frame(1, 0)]).await;
    result.expect("run");

    let entries = sink.entries().await;
    assert_every_final_resolves_once(&entries);
    assert_eq!(stats.snapshot().pending_translations, 0);
}

/// Collecting sink whose first `TranslationFailed` emit takes `delay` (tokio time).
struct FirstFailureSlowSink {
    inner: CollectingSubtitleSink,
    delay: Duration,
    delayed: std::sync::atomic::AtomicBool,
}

#[async_trait::async_trait]
impl kotoha_core::domain::SubtitleSink for FirstFailureSlowSink {
    async fn emit(&self, entry: kotoha_core::domain::SubtitleEntry) -> Result<(), CoreError> {
        if entry.stage == SubtitleStage::TranslationFailed
            && !self.delayed.swap(true, AtomicOrdering::SeqCst)
        {
            tokio::time::sleep(self.delay).await;
        }
        self.inner.emit(entry).await
    }

    async fn clear_source(&self, source: &str) -> Result<(), CoreError> {
        self.inner.clear_source(source).await
    }
}

#[tokio::test(start_paused = true)]
async fn shutdown_timeout_resolves_a_job_still_in_the_job_channel() {
    // One slot and a one-job queue: final 1 is in flight, final 3 overflows the queue and the
    // dispatcher reports final 2 as skipped through a slow sink. Final 4 waits in the job channel
    // until after the shutdown timeout fires, so only draining the channel can resolve it.
    let sink = Arc::new(FirstFailureSlowSink {
        inner: CollectingSubtitleSink::new(),
        delay: Duration::from_millis(1_500),
        delayed: std::sync::atomic::AtomicBool::new(false),
    });
    let pipeline = pipeline_with_config(
        Arc::new(MockSttEngine::new(0.005, 1)),
        Arc::new(DelayByUtteranceTranslator::new(|_| Duration::from_hours(1))),
        sink.clone(),
        |c| {
            c.max_concurrent_translations = 1;
            c.max_pending_translations = 1;
            c.translation_deadline = Duration::from_mins(10);
            c.shutdown_timeout = Duration::from_secs(1);
        },
    );
    let stats = pipeline.stats_handle();
    let mut events = vec![connected(1)];
    events.extend((0..4).map(|seq| sine_frame(1, seq)));
    let (_pipeline, result) = run_with_events(pipeline, events).await;
    result.expect("run");

    let entries = sink.inner.entries().await;
    let skipped = assert_every_final_resolves_once(&entries);
    assert_eq!(skipped, 4, "every final was skipped");
    let snapshot = stats.snapshot();
    assert_eq!(snapshot.shutdown_timeouts, 1);
    assert_eq!(snapshot.translations_skipped, 4);
}

// ---------------------------------------------------------------------------------------------
// Worker abort gaps at shutdown (#65).
// ---------------------------------------------------------------------------------------------

fn connected_source(conn_id: u64, source: &str) -> AudioInputEvent {
    AudioInputEvent::SourceConnected {
        conn_id,
        source: source.to_owned(),
        plugin_version: "0.1.0".to_owned(),
    }
}

/// Entries of `source`, in emit order.
fn entries_of<'a>(
    entries: &'a [kotoha_core::domain::SubtitleEntry],
    source: &str,
) -> Vec<&'a kotoha_core::domain::SubtitleEntry> {
    entries
        .iter()
        .filter(|e| e.speaker_key.source == source)
        .collect()
}

/// Collecting sink that records every entry and then never returns from the first emit of a
/// `FinalPendingTranslation` card.
struct HangOnFirstPendingSink {
    inner: CollectingSubtitleSink,
    hung: std::sync::atomic::AtomicBool,
}

#[async_trait::async_trait]
impl kotoha_core::domain::SubtitleSink for HangOnFirstPendingSink {
    async fn emit(&self, entry: kotoha_core::domain::SubtitleEntry) -> Result<(), CoreError> {
        let hang = entry.stage == SubtitleStage::FinalPendingTranslation
            && !self.hung.swap(true, AtomicOrdering::SeqCst);
        self.inner.emit(entry).await?;
        if hang {
            std::future::pending::<()>().await;
        }
        Ok(())
    }

    async fn clear_source(&self, source: &str) -> Result<(), CoreError> {
        self.inner.clear_source(source).await
    }
}

#[tokio::test(start_paused = true)]
async fn final_card_whose_emit_hangs_still_resolves_after_the_worker_is_aborted() {
    // The worker is aborted at the shutdown timeout while it is still inside the emit of the
    // pending card. The job must already be in the dispatcher's hands at that point, otherwise
    // nothing would ever resolve the card that the sink has shown.
    let sink = Arc::new(HangOnFirstPendingSink {
        inner: CollectingSubtitleSink::new(),
        hung: std::sync::atomic::AtomicBool::new(false),
    });
    let pipeline = pipeline_with_config(
        Arc::new(MockSttEngine::new(0.005, 1)),
        Arc::new(DelayByUtteranceTranslator::new(|_| {
            Duration::from_millis(10)
        })),
        sink.clone(),
        |c| {
            c.translation_deadline = Duration::from_mins(10);
            c.shutdown_timeout = Duration::from_secs(1);
        },
    );
    let stats = pipeline.stats_handle();
    let (_pipeline, result) = run_with_events(pipeline, vec![connected(1), sine_frame(1, 0)]).await;
    result.expect("run");

    assert!(
        sink.hung.load(AtomicOrdering::SeqCst),
        "the pending card's emit hung"
    );
    let entries = sink.inner.entries().await;
    assert_every_final_resolves_once(&entries);
    let snapshot = stats.snapshot();
    assert_eq!(snapshot.shutdown_timeouts, 1);
    assert_eq!(snapshot.pending_translations, 0);
}

#[tokio::test(start_paused = true)]
async fn final_waiting_for_a_full_job_channel_is_not_shown_as_pending() {
    // One slot and a one-job channel. Source "a" fills the slot and the queue, and the dispatcher
    // then reports a queued final as skipped through a slow sink, so it stops receiving for a
    // while. Source "b" puts one final into the channel; its second final has to wait for room.
    // The worker is aborted at the shutdown timeout while waiting: that final must not have been
    // shown as pending, because no job exists for it.
    let sink = Arc::new(FirstFailureSlowSink {
        inner: CollectingSubtitleSink::new(),
        delay: Duration::from_millis(1_500),
        delayed: std::sync::atomic::AtomicBool::new(false),
    });
    let mut pipeline = pipeline_with_config(
        Arc::new(MockSttEngine::new(0.005, 1)),
        Arc::new(DelayByUtteranceTranslator::new(|_| Duration::from_hours(1))),
        sink.clone(),
        |c| {
            c.max_concurrent_translations = 1;
            c.max_pending_translations = 1;
            c.translation_deadline = Duration::from_mins(10);
            c.shutdown_timeout = Duration::from_secs(1);
        },
    );
    let stats = pipeline.stats_handle();
    let (tx, rx) = mpsc::channel(16);
    let task = tokio::spawn(async move { pipeline.run(rx).await });

    tx.send(connected_source(1, "a")).await.unwrap();
    for seq in 0..3 {
        tx.send(source_frame(1, "a", seq)).await.unwrap();
    }
    wait_until(|| sink.delayed.load(AtomicOrdering::SeqCst)).await;

    tx.send(connected_source(2, "b")).await.unwrap();
    tx.send(source_frame(2, "b", 0)).await.unwrap();
    tx.send(source_frame(2, "b", 1)).await.unwrap();
    tokio::time::timeout(Duration::from_secs(30), async {
        while entries_of(&sink.inner.entries().await, "b").is_empty() {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    })
    .await
    .expect("the first final of source b was emitted");
    // Let the worker reach its second final.
    tokio::time::sleep(Duration::from_millis(10)).await;
    drop(tx);
    task.await.expect("join").expect("run");

    let entries = sink.inner.entries().await;
    let skipped = assert_every_final_resolves_once(&entries);
    assert_eq!(skipped, 4, "a1, a2, a3 and b1 were all skipped");
    let b_pending = entries_of(&entries, "b")
        .iter()
        .filter(|e| e.stage == SubtitleStage::FinalPendingTranslation)
        .count();
    assert_eq!(
        b_pending, 1,
        "the final still waiting for room in the job channel was never shown"
    );
    let snapshot = stats.snapshot();
    assert_eq!(snapshot.shutdown_timeouts, 1);
    assert_eq!(snapshot.translations_skipped, 4);
}

/// STT engine whose streams return an Interim and the matching Final for every speech chunk,
/// in one `accept_audio` call.
#[derive(Default)]
struct InterimAndFinalSttEngine {
    next_utterance_id: Arc<std::sync::atomic::AtomicU64>,
}

impl kotoha_core::domain::SttEngine for InterimAndFinalSttEngine {
    fn name(&self) -> &'static str {
        "interim-and-final-stt"
    }

    fn create_stream(
        &self,
        speaker_key: SpeakerKey,
        _src_lang: &LanguageCode,
    ) -> Result<Box<dyn kotoha_core::domain::SttStream>, CoreError> {
        Ok(Box::new(InterimAndFinalSttStream {
            speaker_key,
            next_utterance_id: Arc::clone(&self.next_utterance_id),
        }))
    }
}

struct InterimAndFinalSttStream {
    speaker_key: SpeakerKey,
    next_utterance_id: Arc<std::sync::atomic::AtomicU64>,
}

impl kotoha_core::domain::SttStream for InterimAndFinalSttStream {
    fn accept_audio(
        &mut self,
        samples_16k_mono: &[f32],
        timestamp_ms: u64,
    ) -> Result<Vec<kotoha_core::domain::TranscriptEvent>, CoreError> {
        if samples_16k_mono.is_empty() {
            return Ok(Vec::new());
        }
        let utterance_id =
            UtteranceId(self.next_utterance_id.fetch_add(1, AtomicOrdering::SeqCst) + 1);
        let event = |is_final| kotoha_core::domain::TranscriptEvent {
            utterance_id,
            speaker_key: self.speaker_key.clone(),
            text: "spoken words".to_owned(),
            is_final,
            timestamp_ms,
        };
        Ok(vec![event(false), event(true)])
    }

    fn flush(
        &mut self,
        _timestamp_ms: u64,
    ) -> Result<Vec<kotoha_core::domain::TranscriptEvent>, CoreError> {
        Ok(Vec::new())
    }
}

/// A one-shot flag that threads can wait for without a tokio timer.
///
/// A test that blocks runtime worker threads on purpose cannot rely on tokio timers firing
/// promptly, so it waits for these flags on the blocking pool instead (see
/// [`Signal::wait_async`]).
#[derive(Default)]
struct Signal {
    set: StdMutex<bool>,
    cvar: std::sync::Condvar,
}

impl Signal {
    fn set(&self) {
        *self.set.lock().unwrap() = true;
        self.cvar.notify_all();
    }

    fn is_set(&self) -> bool {
        *self.set.lock().unwrap()
    }

    /// Blocks the calling thread until the flag is set, giving up after a minute.
    #[allow(
        clippy::significant_drop_tightening,
        reason = "false positive: the guard is moved into `Condvar::wait_timeout_while`"
    )]
    fn wait(&self) -> bool {
        let guard = self.set.lock().unwrap();
        let (guard, _) = self
            .cvar
            .wait_timeout_while(guard, Duration::from_mins(1), |set| !*set)
            .unwrap();
        *guard
    }

    async fn wait_async(self: &Arc<Self>) {
        let signal = Arc::clone(self);
        let set = tokio::task::spawn_blocking(move || signal.wait())
            .await
            .unwrap();
        assert!(set, "signal set in time");
    }
}

/// A one-shot gate that a sink or STT stream blocks on synchronously (holding its thread, as a
/// call stuck in blocking code would), with a [`Signal`] telling the test that it is blocked.
#[derive(Default)]
struct ThreadLatch {
    entered: Arc<Signal>,
    open: Signal,
}

impl ThreadLatch {
    fn block(&self) {
        self.entered.set();
        self.open.wait();
    }

    fn release(&self) {
        self.open.set();
    }

    fn is_entered(&self) -> bool {
        self.entered.is_set()
    }
}

/// Collecting sink that blocks its thread inside the first Interim emit of source "b" and the
/// first `TranslationFailed` emit of source "a" until the test releases each latch, and signals
/// `b_final` once a card other than an Interim has been emitted for source "b".
#[derive(Default)]
struct ThreadBlockingSink {
    inner: CollectingSubtitleSink,
    b_interim: ThreadLatch,
    a_failure: ThreadLatch,
    b_final: Arc<Signal>,
}

#[async_trait::async_trait]
impl kotoha_core::domain::SubtitleSink for ThreadBlockingSink {
    async fn emit(&self, entry: kotoha_core::domain::SubtitleEntry) -> Result<(), CoreError> {
        let source = entry.speaker_key.source.clone();
        let stage = entry.stage;
        self.inner.emit(entry).await?;
        if source == "b" && stage != SubtitleStage::Interim {
            self.b_final.set();
        }
        if source == "b" && stage == SubtitleStage::Interim && !self.b_interim.is_entered() {
            self.b_interim.block();
        }
        if source == "a"
            && stage == SubtitleStage::TranslationFailed
            && !self.a_failure.is_entered()
        {
            self.a_failure.block();
        }
        Ok(())
    }

    async fn clear_source(&self, source: &str) -> Result<(), CoreError> {
        self.inner.clear_source(source).await
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn worker_finishing_its_poll_after_the_shutdown_drain_reports_its_final_as_skipped() {
    // `abort` does not preempt a task that is being polled on another thread. The worker of
    // source "b" is held inside its Interim emit (blocking its thread) while the shutdown times
    // out, the worker is aborted and the dispatcher drains the job channel; the dispatcher is
    // then held inside a skip report while the worker resumes and reaches its final in the same
    // poll. That final must not become a pending card that nobody resolves.
    let sink = Arc::new(ThreadBlockingSink::default());
    let translator = Arc::new(DelayByUtteranceTranslator::new(|_| Duration::from_hours(1)));
    let captured = Arc::clone(&translator.captured_requests);
    let mut pipeline = pipeline_with_config(
        Arc::new(InterimAndFinalSttEngine::default()),
        translator,
        sink.clone(),
        |c| {
            c.translation_deadline = Duration::from_mins(10);
            c.shutdown_timeout = Duration::from_millis(100);
        },
    );
    let stats = pipeline.stats_handle();
    let (tx, rx) = mpsc::channel(16);
    let task = tokio::spawn(async move { pipeline.run(rx).await });

    tx.send(connected_source(1, "a")).await.unwrap();
    tx.send(source_frame(1, "a", 0)).await.unwrap();
    wait_until(|| captured.lock().unwrap().len() == 1).await;
    tx.send(connected_source(2, "b")).await.unwrap();
    tx.send(source_frame(2, "b", 0)).await.unwrap();
    // From here on a runtime thread is blocked, so the test waits without tokio timers.
    sink.b_interim.entered.wait_async().await;

    drop(tx);
    // The shutdown times out, aborts the (still running) worker, and the dispatcher starts
    // reporting the in-flight final of source "a" as skipped.
    sink.a_failure.entered.wait_async().await;
    sink.b_interim.release();
    sink.b_final.wait_async().await;
    sink.a_failure.release();
    task.await.expect("join").expect("run");

    let entries = sink.inner.entries().await;
    assert_every_final_resolves_once(&entries);
    let b = entries_of(&entries, "b");
    assert_eq!(
        b.len(),
        2,
        "source b got its Interim card and one final card"
    );
    assert_eq!(b[0].stage, SubtitleStage::Interim);
    assert_eq!(
        b[1].stage,
        SubtitleStage::TranslationFailed,
        "the final reached after the drain is reported as skipped, not as pending"
    );
    assert_eq!(
        b[1].failure_reason.as_deref(),
        Some(TRANSLATION_SKIPPED_REASON)
    );
    let snapshot = stats.snapshot();
    assert_eq!(snapshot.shutdown_timeouts, 1);
    assert_eq!(snapshot.translations_skipped, 2);
}

/// STT engine whose streams return an Interim from their first `accept_audio` call and block
/// (on the blocking pool) in every later call until the test releases `latch`. `calls` counts
/// the `accept_audio` calls of all streams.
struct InterimThenHangSttEngine {
    calls: Arc<std::sync::atomic::AtomicUsize>,
    latch: Arc<ThreadLatch>,
}

impl InterimThenHangSttEngine {
    fn new() -> Self {
        Self {
            calls: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            latch: Arc::new(ThreadLatch::default()),
        }
    }
}

impl kotoha_core::domain::SttEngine for InterimThenHangSttEngine {
    fn name(&self) -> &'static str {
        "interim-then-hang-stt"
    }

    fn create_stream(
        &self,
        speaker_key: SpeakerKey,
        _src_lang: &LanguageCode,
    ) -> Result<Box<dyn kotoha_core::domain::SttStream>, CoreError> {
        Ok(Box::new(InterimThenHangSttStream {
            speaker_key,
            calls: Arc::clone(&self.calls),
            latch: Arc::clone(&self.latch),
            interim_sent: false,
        }))
    }
}

struct InterimThenHangSttStream {
    speaker_key: SpeakerKey,
    calls: Arc<std::sync::atomic::AtomicUsize>,
    latch: Arc<ThreadLatch>,
    interim_sent: bool,
}

impl kotoha_core::domain::SttStream for InterimThenHangSttStream {
    fn accept_audio(
        &mut self,
        _samples_16k_mono: &[f32],
        timestamp_ms: u64,
    ) -> Result<Vec<kotoha_core::domain::TranscriptEvent>, CoreError> {
        self.calls.fetch_add(1, AtomicOrdering::SeqCst);
        if !std::mem::replace(&mut self.interim_sent, true) {
            return Ok(vec![kotoha_core::domain::TranscriptEvent {
                utterance_id: UtteranceId(1),
                speaker_key: self.speaker_key.clone(),
                text: "spoken words".to_owned(),
                is_final: false,
                timestamp_ms,
            }]);
        }
        self.latch.block();
        Ok(Vec::new())
    }

    fn flush(
        &mut self,
        _timestamp_ms: u64,
    ) -> Result<Vec<kotoha_core::domain::TranscriptEvent>, CoreError> {
        Ok(Vec::new())
    }
}

#[tokio::test]
async fn interim_card_of_a_worker_aborted_at_shutdown_is_resolved() {
    // The STT call after the first Interim hangs, so the worker is aborted at the shutdown
    // timeout with its utterance still open. Its Interim card must not stay on screen.
    let stt = Arc::new(InterimThenHangSttEngine::new());
    let latch = Arc::clone(&stt.latch);
    let sink = Arc::new(CollectingSubtitleSink::new());
    let mut pipeline = pipeline_with_config(
        stt,
        Arc::new(MockTranslator::new("mock", "[ja] ")),
        sink.clone(),
        |c| c.shutdown_timeout = Duration::from_millis(200),
    );
    let stats = pipeline.stats_handle();
    let (tx, rx) = mpsc::channel(16);
    let task = tokio::spawn(async move { pipeline.run(rx).await });
    tx.send(connected(1)).await.unwrap();
    tx.send(sine_frame(1, 0)).await.unwrap();
    tokio::time::timeout(Duration::from_secs(30), async {
        while sink.entries().await.is_empty() {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    })
    .await
    .expect("the Interim card was emitted");
    tx.send(sine_frame(1, 1)).await.unwrap();
    latch.entered.wait_async().await;
    drop(tx);
    let outcome = task.await;
    latch.release();
    outcome.expect("join").expect("run");

    let entries = sink.entries().await;
    assert_eq!(entries.len(), 2, "an Interim card and its resolution");
    assert_eq!(entries[0].stage, SubtitleStage::Interim);
    assert_eq!(entries[1].utterance_id, entries[0].utterance_id);
    assert_eq!(entries[1].src_text, entries[0].src_text);
    assert_eq!(
        entries[1].stage,
        SubtitleStage::TranslationFailed,
        "the open Interim card is resolved when its worker is abandoned"
    );
    assert_eq!(
        entries[1].failure_reason.as_deref(),
        Some(TRANSLATION_SKIPPED_REASON)
    );
    let snapshot = stats.snapshot();
    assert_eq!(snapshot.shutdown_timeouts, 1);
    assert_eq!(snapshot.synthesized_finals, 1);
    assert_eq!(snapshot.translations_skipped, 1);
}

/// Collecting sink whose first `TranslationFailed` emit never returns.
struct HangOnFirstFailureSink {
    inner: CollectingSubtitleSink,
    hung: std::sync::atomic::AtomicBool,
}

#[async_trait::async_trait]
impl kotoha_core::domain::SubtitleSink for HangOnFirstFailureSink {
    async fn emit(&self, entry: kotoha_core::domain::SubtitleEntry) -> Result<(), CoreError> {
        if entry.stage == SubtitleStage::TranslationFailed
            && !self.hung.swap(true, AtomicOrdering::SeqCst)
        {
            std::future::pending::<()>().await;
        }
        self.inner.emit(entry).await
    }

    async fn clear_source(&self, source: &str) -> Result<(), CoreError> {
        self.inner.clear_source(source).await
    }
}

#[tokio::test(start_paused = true)]
async fn pipeline_reused_after_an_abandoned_shutdown_keeps_translating_in_order() {
    // Run 1 times out with one final in flight and one queued, and the sink hangs on the skip
    // report of the first, so the dispatcher is abandoned before it reports the second. The
    // hung report must not keep the source gate held from a detached task, and the final that
    // was never resolved must not hold back the context window of run 2.
    let translator = Arc::new(DelayByUtteranceTranslator::new(|id| {
        if id <= 2 {
            Duration::from_hours(1)
        } else {
            Duration::from_millis(10)
        }
    }));
    let captured = Arc::clone(&translator.captured_requests);
    let sink = Arc::new(HangOnFirstFailureSink {
        inner: CollectingSubtitleSink::new(),
        hung: std::sync::atomic::AtomicBool::new(false),
    });
    let pipeline = pipeline_with_config(
        Arc::new(MockSttEngine::new(0.005, 1)),
        translator,
        sink.clone(),
        |c| {
            c.max_concurrent_translations = 1;
            c.translation_deadline = Duration::from_mins(10);
            c.shutdown_timeout = Duration::from_secs(1);
        },
    );
    let stats = pipeline.stats_handle();
    let (mut pipeline, result) = run_with_events(
        pipeline,
        vec![connected(1), sine_frame(1, 0), sine_frame(1, 1)],
    )
    .await;
    result.expect("run 1");
    assert!(
        sink.hung.load(AtomicOrdering::SeqCst),
        "the skip report of run 1 hung"
    );
    assert_eq!(stats.snapshot().shutdown_timeouts, 1);
    assert_eq!(
        captured.lock().unwrap().len(),
        1,
        "the second final of run 1 never started translating"
    );

    let (tx, rx) = mpsc::channel(16);
    let task = tokio::spawn(async move { pipeline.run(rx).await });
    tx.send(connected(1)).await.unwrap();
    tx.send(sine_frame(1, 2)).await.unwrap();
    wait_for_phase_c(&sink.inner, 1).await;
    tx.send(sine_frame(1, 3)).await.unwrap();
    wait_for_phase_c(&sink.inner, 2).await;
    drop(tx);
    task.await.expect("join").expect("run 2");

    let entries = sink.inner.entries().await;
    let translated: Vec<_> = entries
        .iter()
        .filter(|e| e.stage == SubtitleStage::Translated)
        .collect();
    assert_eq!(translated.len(), 2, "both finals of run 2 were translated");
    let requests = captured.lock().unwrap().clone();
    assert_eq!(requests.len(), 3);
    let history = &requests[2].context.recent_history;
    assert_eq!(
        history.len(),
        1,
        "the first final of run 2 entered the context window of the second"
    );
    assert_eq!(history[0].original_text, translated[0].src_text);
    assert_eq!(stats.snapshot().shutdown_timeouts, 1);
}

// ---------------------------------------------------------------------------------------------
// Follow-ups from the shutdown review (#67).
// ---------------------------------------------------------------------------------------------

/// Collecting sink whose `FinalPendingTranslation` emits take `delay` (tokio time) before the
/// card is recorded.
struct SlowPendingSink {
    inner: CollectingSubtitleSink,
    delay: Duration,
}

#[async_trait::async_trait]
impl kotoha_core::domain::SubtitleSink for SlowPendingSink {
    async fn emit(&self, entry: kotoha_core::domain::SubtitleEntry) -> Result<(), CoreError> {
        if entry.stage == SubtitleStage::FinalPendingTranslation {
            tokio::time::sleep(self.delay).await;
        }
        self.inner.emit(entry).await
    }

    async fn clear_source(&self, source: &str) -> Result<(), CoreError> {
        self.inner.clear_source(source).await
    }
}

#[tokio::test(start_paused = true)]
async fn translated_card_never_overtakes_its_slow_pending_card() {
    // The translator returns at once, but showing the pending card takes 200 ms. The job is
    // queued before that emit starts, so only the source gate, held across the emit, keeps the
    // Translated card from reaching the sink first.
    let sink = Arc::new(SlowPendingSink {
        inner: CollectingSubtitleSink::new(),
        delay: Duration::from_millis(200),
    });
    let pipeline = pipeline_with(
        Arc::new(MockSttEngine::new(0.005, 1)),
        Arc::new(MockTranslator::new("mock", "[ja] ")),
        sink.clone(),
    );
    let (_pipeline, result) = run_with_events(pipeline, vec![connected(1), sine_frame(1, 0)]).await;
    result.expect("run");

    let entries = sink.inner.entries().await;
    let stages: Vec<SubtitleStage> = entries
        .iter()
        .map(|e| e.stage)
        .filter(|stage| *stage != SubtitleStage::Interim)
        .collect();
    assert_eq!(
        stages,
        vec![
            SubtitleStage::FinalPendingTranslation,
            SubtitleStage::Translated
        ],
        "the translated card is emitted after the pending card of its utterance"
    );
}

#[tokio::test]
async fn hung_interim_report_of_one_source_does_not_keep_another_from_being_fenced() {
    // Both sources' workers are aborted at the shutdown timeout with an Interim card open, and
    // the sink never returns from the first skip report. Whichever source that report belongs
    // to, the other source must still be fenced and get its report, and the hung report must
    // not keep its source's gate held into the next run.
    let stt = Arc::new(InterimThenHangSttEngine::new());
    let calls = Arc::clone(&stt.calls);
    let latch = Arc::clone(&stt.latch);
    let sink = Arc::new(HangOnFirstFailureSink {
        inner: CollectingSubtitleSink::new(),
        hung: std::sync::atomic::AtomicBool::new(false),
    });
    let mut pipeline = pipeline_with_config(
        stt,
        Arc::new(MockTranslator::new("mock", "[ja] ")),
        sink.clone(),
        |c| c.shutdown_timeout = Duration::from_millis(200),
    );
    let stats = pipeline.stats_handle();
    let (tx, rx) = mpsc::channel(16);
    let task = tokio::spawn(async move {
        let result = pipeline.run(rx).await;
        (pipeline, result)
    });
    tx.send(connected_source(1, "a")).await.unwrap();
    tx.send(connected_source(2, "b")).await.unwrap();
    tx.send(source_frame(1, "a", 0)).await.unwrap();
    tx.send(source_frame(2, "b", 0)).await.unwrap();
    tokio::time::timeout(Duration::from_secs(30), async {
        while sink.inner.entries().await.len() < 2 {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    })
    .await
    .expect("both Interim cards were emitted");
    tx.send(source_frame(1, "a", 1)).await.unwrap();
    tx.send(source_frame(2, "b", 1)).await.unwrap();
    // Both workers are now stuck in their second STT call.
    wait_until(|| calls.load(AtomicOrdering::SeqCst) == 4).await;
    drop(tx);
    let outcome = task.await;
    latch.release();
    let (mut pipeline, result) = outcome.expect("join");
    result.expect("run 1");

    assert!(
        sink.hung.load(AtomicOrdering::SeqCst),
        "one skip report hung"
    );
    let entries = sink.inner.entries().await;
    let interims = entries
        .iter()
        .filter(|e| e.stage == SubtitleStage::Interim)
        .count();
    assert_eq!(interims, 2, "each source showed one Interim card");
    let resolved: Vec<_> = entries
        .iter()
        .filter(|e| e.stage == SubtitleStage::TranslationFailed)
        .collect();
    assert_eq!(
        resolved.len(),
        1,
        "the source whose report did not hang still got its Interim card resolved"
    );
    assert_eq!(
        resolved[0].failure_reason.as_deref(),
        Some(TRANSLATION_SKIPPED_REASON)
    );
    let snapshot = stats.snapshot();
    assert_eq!(snapshot.shutdown_timeouts, 1);
    assert_eq!(
        snapshot.synthesized_finals, 2,
        "both open cards were reported, the hung one included"
    );
    assert_eq!(snapshot.translations_skipped, 2);

    // Run 2: both sources, including the one whose report hung, translate again.
    let run_1_len = entries.len();
    let (tx, rx) = mpsc::channel(16);
    let task = tokio::spawn(async move { pipeline.run(rx).await });
    tx.send(connected_source(1, "a")).await.unwrap();
    tx.send(connected_source(2, "b")).await.unwrap();
    tx.send(source_frame(1, "a", 2)).await.unwrap();
    tx.send(source_frame(2, "b", 2)).await.unwrap();
    drop(tx);
    task.await.expect("join").expect("run 2");

    let entries = sink.inner.entries().await;
    for source in ["a", "b"] {
        let translated = entries_of(&entries[run_1_len..], source)
            .iter()
            .filter(|e| e.stage == SubtitleStage::Translated)
            .count();
        assert_eq!(translated, 1, "every source translates in the next run");
    }
    assert_eq!(stats.snapshot().shutdown_timeouts, 1);
}

#[tokio::test(start_paused = true)]
async fn turn_completed_behind_an_unresolved_final_enters_the_next_runs_context() {
    // Run 1 has three finals in flight: the first two hang, the third is translated at once but
    // has to wait for them before it may enter the context window. The shutdown times out and
    // the sink hangs on the first skip report, so the dispatcher is abandoned before it has
    // resolved both hung finals. The third turn must not be lost with them: it is part of the
    // conversation that run 2 translates.
    let translator = Arc::new(DelayByUtteranceTranslator::new(|id| {
        if id <= 2 {
            Duration::from_hours(1)
        } else {
            Duration::from_millis(10)
        }
    }));
    let captured = Arc::clone(&translator.captured_requests);
    let sink = Arc::new(HangOnFirstFailureSink {
        inner: CollectingSubtitleSink::new(),
        hung: std::sync::atomic::AtomicBool::new(false),
    });
    let pipeline = pipeline_with_config(
        Arc::new(MockSttEngine::new(0.005, 1)),
        translator,
        sink.clone(),
        |c| {
            c.max_concurrent_translations = 3;
            c.translation_deadline = Duration::from_mins(10);
            c.shutdown_timeout = Duration::from_secs(1);
        },
    );
    let stats = pipeline.stats_handle();
    let (mut pipeline, result) = run_with_events(
        pipeline,
        vec![
            connected(1),
            sine_frame(1, 0),
            sine_frame(1, 1),
            sine_frame(1, 2),
        ],
    )
    .await;
    result.expect("run 1");
    assert!(
        sink.hung.load(AtomicOrdering::SeqCst),
        "the skip report of run 1 hung"
    );
    assert_eq!(stats.snapshot().shutdown_timeouts, 1);
    let entries = sink.inner.entries().await;
    let translated: Vec<_> = entries
        .iter()
        .filter(|e| e.stage == SubtitleStage::Translated)
        .collect();
    assert_eq!(
        translated.len(),
        1,
        "only the third final of run 1 was translated"
    );
    let third_text = translated[0].src_text.clone();

    let (tx, rx) = mpsc::channel(16);
    let task = tokio::spawn(async move { pipeline.run(rx).await });
    tx.send(connected(1)).await.unwrap();
    tx.send(sine_frame(1, 3)).await.unwrap();
    drop(tx);
    task.await.expect("join").expect("run 2");

    let requests = captured.lock().unwrap().clone();
    assert_eq!(requests.len(), 4);
    let history: Vec<&str> = requests[3]
        .context
        .recent_history
        .iter()
        .map(|turn| turn.original_text.as_str())
        .collect();
    assert_eq!(
        history,
        vec![third_text.as_str()],
        "the turn completed behind the unresolved finals entered the context window"
    );
}

/// STT engine whose streams return an Interim of a new utterance for every speech chunk and
/// never a final (so each Interim supersedes the previous utterance's card).
#[derive(Default)]
struct InterimOnlySttEngine {
    next_utterance_id: Arc<std::sync::atomic::AtomicU64>,
}

impl kotoha_core::domain::SttEngine for InterimOnlySttEngine {
    fn name(&self) -> &'static str {
        "interim-only-stt"
    }

    fn create_stream(
        &self,
        speaker_key: SpeakerKey,
        _src_lang: &LanguageCode,
    ) -> Result<Box<dyn kotoha_core::domain::SttStream>, CoreError> {
        Ok(Box::new(InterimOnlySttStream {
            speaker_key,
            next_utterance_id: Arc::clone(&self.next_utterance_id),
        }))
    }
}

struct InterimOnlySttStream {
    speaker_key: SpeakerKey,
    next_utterance_id: Arc<std::sync::atomic::AtomicU64>,
}

impl kotoha_core::domain::SttStream for InterimOnlySttStream {
    fn accept_audio(
        &mut self,
        samples_16k_mono: &[f32],
        timestamp_ms: u64,
    ) -> Result<Vec<kotoha_core::domain::TranscriptEvent>, CoreError> {
        if samples_16k_mono.is_empty() {
            return Ok(Vec::new());
        }
        let id = self.next_utterance_id.fetch_add(1, AtomicOrdering::SeqCst) + 1;
        Ok(vec![kotoha_core::domain::TranscriptEvent {
            utterance_id: UtteranceId(id),
            speaker_key: self.speaker_key.clone(),
            text: format!("words {id}"),
            is_final: false,
            timestamp_ms,
        }])
    }

    fn flush(
        &mut self,
        _timestamp_ms: u64,
    ) -> Result<Vec<kotoha_core::domain::TranscriptEvent>, CoreError> {
        Ok(Vec::new())
    }
}

#[tokio::test(start_paused = true)]
async fn interim_card_superseded_without_a_final_is_resolved() {
    // Utterance 1 never gets a final: the speaker's next Interim belongs to utterance 2. The card
    // of utterance 1 must be resolved instead of staying on screen untracked.
    let sink = Arc::new(CollectingSubtitleSink::new());
    let pipeline = pipeline_with(
        Arc::new(InterimOnlySttEngine::default()),
        Arc::new(MockTranslator::new("mock", "[ja] ")),
        sink.clone(),
    );
    let stats = pipeline.stats_handle();
    let (_pipeline, result) = run_with_events(
        pipeline,
        vec![connected(1), sine_frame(1, 0), sine_frame(1, 1)],
    )
    .await;
    result.expect("run");

    let entries = sink.entries().await;
    let stages_of = |id: u64| -> Vec<SubtitleStage> {
        entries
            .iter()
            .filter(|e| e.utterance_id == UtteranceId(id))
            .map(|e| e.stage)
            .collect()
    };
    assert_eq!(
        stages_of(1),
        vec![SubtitleStage::Interim, SubtitleStage::TranslationFailed],
        "the superseded card is resolved"
    );
    let superseded = entries
        .iter()
        .find(|e| e.utterance_id == UtteranceId(1) && e.stage == SubtitleStage::TranslationFailed)
        .expect("resolution of utterance 1");
    assert_eq!(
        superseded.failure_reason.as_deref(),
        Some(TRANSLATION_SKIPPED_REASON)
    );
    assert_eq!(superseded.src_text, "words 1");
    assert_eq!(
        stages_of(2),
        vec![
            SubtitleStage::Interim,
            SubtitleStage::FinalPendingTranslation,
            SubtitleStage::Translated
        ],
        "the open utterance is finalized and translated at shutdown as before"
    );
    let snapshot = stats.snapshot();
    assert_eq!(snapshot.synthesized_finals, 2);
    assert_eq!(snapshot.translations_skipped, 1);
    assert_eq!(snapshot.shutdown_timeouts, 0);
}

#[tokio::test(start_paused = true)]
async fn worker_aborted_while_reporting_a_superseded_interim_reports_only_the_shown_card() {
    // The skip report of utterance 1 (superseded by the Interim of utterance 2) hangs, so the
    // worker is aborted at the shutdown timeout inside that emit. Utterance 1 is still on screen
    // and must be reported by the shutdown fence; utterance 2 was never shown and must not be.
    let sink = Arc::new(HangOnFirstFailureSink {
        inner: CollectingSubtitleSink::new(),
        hung: std::sync::atomic::AtomicBool::new(false),
    });
    let pipeline = pipeline_with_config(
        Arc::new(InterimOnlySttEngine::default()),
        Arc::new(MockTranslator::new("mock", "[ja] ")),
        sink.clone(),
        |c| c.shutdown_timeout = Duration::from_secs(1),
    );
    let stats = pipeline.stats_handle();
    let (_pipeline, result) = run_with_events(
        pipeline,
        vec![connected(1), sine_frame(1, 0), sine_frame(1, 1)],
    )
    .await;
    result.expect("run");

    assert!(
        sink.hung.load(AtomicOrdering::SeqCst),
        "the skip report of the superseded card hung"
    );
    let entries = sink.inner.entries().await;
    let stages: Vec<(u64, SubtitleStage)> = entries
        .iter()
        .map(|e| (e.utterance_id.0, e.stage))
        .collect();
    assert_eq!(
        stages,
        vec![
            (1, SubtitleStage::Interim),
            (1, SubtitleStage::TranslationFailed)
        ],
        "only the card on screen is resolved, by the shutdown fence"
    );
    assert_eq!(
        entries[1].failure_reason.as_deref(),
        Some(TRANSLATION_SKIPPED_REASON)
    );
    assert_eq!(stats.snapshot().shutdown_timeouts, 1);
}

/// STT engine whose streams return an Interim of utterance 1 for the first speech chunk and a
/// Final of utterance 2 (with no Interim of its own) for the second.
struct InterimThenOtherFinalSttEngine;

impl kotoha_core::domain::SttEngine for InterimThenOtherFinalSttEngine {
    fn name(&self) -> &'static str {
        "interim-then-other-final-stt"
    }

    fn create_stream(
        &self,
        speaker_key: SpeakerKey,
        _src_lang: &LanguageCode,
    ) -> Result<Box<dyn kotoha_core::domain::SttStream>, CoreError> {
        Ok(Box::new(InterimThenOtherFinalSttStream {
            speaker_key,
            calls: 0,
        }))
    }
}

struct InterimThenOtherFinalSttStream {
    speaker_key: SpeakerKey,
    calls: u64,
}

impl kotoha_core::domain::SttStream for InterimThenOtherFinalSttStream {
    fn accept_audio(
        &mut self,
        samples_16k_mono: &[f32],
        timestamp_ms: u64,
    ) -> Result<Vec<kotoha_core::domain::TranscriptEvent>, CoreError> {
        if samples_16k_mono.is_empty() {
            return Ok(Vec::new());
        }
        self.calls += 1;
        let (id, text, is_final) = match self.calls {
            1 => (1, "first words", false),
            2 => (2, "second words", true),
            _ => return Ok(Vec::new()),
        };
        Ok(vec![kotoha_core::domain::TranscriptEvent {
            utterance_id: UtteranceId(id),
            speaker_key: self.speaker_key.clone(),
            text: text.to_owned(),
            is_final,
            timestamp_ms,
        }])
    }

    fn flush(
        &mut self,
        _timestamp_ms: u64,
    ) -> Result<Vec<kotoha_core::domain::TranscriptEvent>, CoreError> {
        Ok(Vec::new())
    }
}

#[tokio::test(start_paused = true)]
async fn final_of_another_utterance_resolves_the_open_interim_once() {
    // Utterance 1 has an open Interim card when the Final of utterance 2 arrives. Its card must
    // be resolved as skipped right away, before the new final is shown, and only once: it must
    // not be finalized again from the last interim text when the stream closes.
    let sink = Arc::new(CollectingSubtitleSink::new());
    let pipeline = pipeline_with(
        Arc::new(InterimThenOtherFinalSttEngine),
        Arc::new(MockTranslator::new("mock", "[ja] ")),
        sink.clone(),
    );
    let stats = pipeline.stats_handle();
    let (_pipeline, result) = run_with_events(
        pipeline,
        vec![connected(1), sine_frame(1, 0), sine_frame(1, 1)],
    )
    .await;
    result.expect("run");

    let entries = sink.entries().await;
    let stages: Vec<(u64, SubtitleStage)> = entries
        .iter()
        .map(|e| (e.utterance_id.0, e.stage))
        .collect();
    assert_eq!(
        stages,
        vec![
            (1, SubtitleStage::Interim),
            (1, SubtitleStage::TranslationFailed),
            (2, SubtitleStage::FinalPendingTranslation),
            (2, SubtitleStage::Translated)
        ],
        "the open card is resolved once, before the new final"
    );
    assert_eq!(
        entries[1].failure_reason.as_deref(),
        Some(TRANSLATION_SKIPPED_REASON)
    );
    assert_eq!(entries[1].src_text, "first words");
    let snapshot = stats.snapshot();
    assert_eq!(snapshot.synthesized_finals, 1);
    assert_eq!(snapshot.translations_skipped, 1);
    assert_eq!(snapshot.shutdown_timeouts, 0);
}
