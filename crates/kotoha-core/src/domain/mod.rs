//! Innermost Domain Layer: entities, value objects, pure rules, and port traits.
//!
//! Contains zero I/O or transport dependencies (`tokio::net`, `interprocess`, HTTP, ML runtimes).

pub mod entities;
pub mod error;
pub mod logic;
pub mod model_catalog;
pub mod ports;
pub mod secret;

pub use entities::{
    url_origin, AudioChunk, AudioInputEvent, ComputeDevice, DisconnectReason, GlossaryEntry,
    GlossaryProfile, GlossarySettings, HistoryEntry, LanguageCode, MergedGlossary, ModelBackend,
    PreprocessedAudio, SpeakerKey, SttDecodingMethod, SttHotwordsConfig, SubtitleEntry,
    SubtitleStage, TalkingState, TranscriptEvent, TranslateContext, TranslationProviderConfig,
    TranslationRequest, TranslationResult, UtteranceId, DEFAULT_HOTWORDS_SCORE,
};
pub use error::{CoreError, ErrorScope};
pub use logic::{
    protect_terms, restore_terms, ContextWindow, GlossaryPlaceholderGuard, PreFilter,
    DEFAULT_CONTEXT_WINDOW_CAPACITY,
};
pub use model_catalog::{
    builtin_model_catalog, default_model_catalog, validate_model_file_path, LicenseCaution,
    ModelCatalogManifest, ModelFile, ModelProfile, BUILTIN_MODEL_CATALOG_JSON,
    MAX_MODEL_FILE_PATH_DEPTH, MAX_MODEL_FILE_PATH_LEN, MODEL_CATALOG_SCHEMA_VERSION,
    PENDING_RELEASE_MANIFEST_SHA256,
};
pub use ports::{
    GlossaryRepository, Resampler, SecretStore, SecretWriter, SttEngine, SttStream, SubtitleSink,
    Translator, TranslatorFactory,
};
pub use secret::{
    all_persisted_secret_refs, openai_key_origin_matches, ProviderSecretKind, Secret, SecretRef,
    MAX_SECRET_KEY_LEN, MAX_SECRET_REF_LEN, MAX_SECRET_URL_LEN, REDACTED,
};
