/**
 * UI-facing type barrel.
 *
 * Every type that crosses the Tauri boundary is generated from Rust (`ts-rs`) into
 * `./generated/` — do not redefine them here. Regenerate with
 * `KOTOHA_UPDATE_TS_BINDINGS=1 cargo test --manifest-path app/src-tauri/Cargo.toml --test ts_bindings_test`.
 * Only UI-local helper aliases live in this file.
 */
import type { TranslationProviderConfig } from './generated/TranslationProviderConfig';

export type { AppRuntimeState } from './generated/AppRuntimeState';
export type { ComputeDevice } from './generated/ComputeDevice';
export type { ConnectionState } from './generated/ConnectionState';
export type { ConnectionStatus } from './generated/ConnectionStatus';
export type { DownloadProgressEvent } from './generated/DownloadProgressEvent';
export type { GlossaryProfileSummary } from './generated/GlossaryProfileSummary';
export type { GlossarySettingsState } from './generated/GlossarySettingsState';
export type { HostOsPlatform } from './generated/HostOsPlatform';
export type { LicenseCaution } from './generated/LicenseCaution';
export type { ModelBackend } from './generated/ModelBackend';
export type { ModelCatalogManifest } from './generated/ModelCatalogManifest';
export type { ModelDownloadStatus } from './generated/ModelDownloadStatus';
export type { ModelFile } from './generated/ModelFile';
export type { ModelProfile } from './generated/ModelProfile';
export type { OverlayDisplayOptions } from './generated/OverlayDisplayOptions';
export type { OverlayFontFamily } from './generated/OverlayFontFamily';
export type { OverlayStyleUpdateInput } from './generated/OverlayStyleUpdateInput';
export type { PluginInstallResult } from './generated/PluginInstallResult';
export type { PluginInstallStatus } from './generated/PluginInstallStatus';
export type { ProviderSecretKind } from './generated/ProviderSecretKind';
export type { SecretStatus } from './generated/SecretStatus';
export type { SpeakerKey } from './generated/SpeakerKey';
export type { SubtitleEntry } from './generated/SubtitleEntry';
export type { SubtitleStage } from './generated/SubtitleStage';
export type { TranslationProviderConfig } from './generated/TranslationProviderConfig';
export type { TranslatorStatus } from './generated/TranslatorStatus';

/** Discriminant of {@link TranslationProviderConfig} (`"local_model"`, `"deepl"`, ...). */
export type TranslationProviderType = TranslationProviderConfig['type'];
