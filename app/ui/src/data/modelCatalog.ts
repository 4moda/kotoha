import catalogManifestJson from '../../../../crates/kotoha-core/assets/model-catalog.json';
import type {
  ComputeDevice,
  ModelCatalogManifest,
  ModelProfile,
  TranslationProviderConfig,
  TranslationProviderType,
} from '../types/kotoha';

/** Placeholder digest carried by manifest files whose release artifacts are not hosted yet. */
export const PENDING_RELEASE_MANIFEST_SHA256 = 'pending-release-manifest';

/**
 * The built-in model catalog manifest — the very file Rust embeds with `include_str!`
 * (`crates/kotoha-core/assets/model-catalog.json`). Rust validates it in
 * `domain_model_catalog_test`; inside Tauri the UI uses `AppRuntimeState.model_catalog` instead,
 * so this copy only feeds the browser demo / mock bridge and tests.
 */
export const BUNDLED_MODEL_CATALOG_MANIFEST =
  catalogManifestJson as unknown as ModelCatalogManifest;

export const BUNDLED_MODEL_CATALOG: readonly ModelProfile[] = BUNDLED_MODEL_CATALOG_MANIFEST.models;

/** Looks up `modelId`, falling back to the first catalog entry (`undefined` for an empty catalog). */
export function findModelProfile(
  catalog: readonly ModelProfile[],
  modelId: string,
): ModelProfile | undefined {
  return catalog.find((profile) => profile.model_id === modelId) ?? catalog[0];
}

/** `true` while any file of `profile` still carries the pending SHA-256 placeholder. */
export function hasPendingHashes(profile: ModelProfile): boolean {
  return profile.files.some((file) => file.sha256 === PENDING_RELEASE_MANIFEST_SHA256);
}

export const COMPUTE_DEVICES: ReadonlyArray<{
  value: ComputeDevice;
  label: string;
  hint: string;
}> = [
  { value: 'auto', label: 'Auto', hint: 'Prefer CUDA/Metal when detected, fallback to CPU' },
  { value: 'cpu', label: 'CPU', hint: 'Cross-platform int8 inference without GPU' },
  { value: 'cuda', label: 'CUDA', hint: 'NVIDIA GPU acceleration (Windows / Linux)' },
  { value: 'metal', label: 'Metal', hint: 'Apple Silicon GPU acceleration (macOS)' },
];

export const PROVIDER_METADATA: ReadonlyArray<{
  type: TranslationProviderType;
  label: string;
  badge: string;
  description: string;
}> = [
  {
    type: 'local_model',
    label: 'Local Model (NMT)',
    badge: 'Offline Default',
    description: 'Zero-cost offline CTranslate2 neural machine translation with SHA-256 verified models.',
  },
  {
    type: 'openai_compatible',
    label: 'OpenAI-Compatible LLM',
    badge: 'Context-Aware',
    description: 'Supports OpenAI, Gemini OpenAI endpoint, or local Ollama / LM Studio with conversation context.',
  },
  {
    type: 'deepl',
    label: 'DeepL API',
    badge: 'Cloud API',
    description: 'Official DeepL Free or Pro API.',
  },
  {
    type: 'google_cloud',
    label: 'Google Cloud Translation',
    badge: 'Cloud API',
    description: 'Official Google Cloud Translation REST API v2/v3 (no scraping endpoints).',
  },
  {
    type: 'gas_webhook',
    label: 'GAS / Custom HTTP Proxy',
    badge: 'BYO Endpoint',
    description: 'User-deployed Google Apps Script LanguageApp webhook or custom JSON proxy.',
  },
  {
    type: 'mock',
    label: 'Mock Translator',
    badge: 'Dev / QA',
    description: 'Deterministic offline echo translator for pipeline and UI verification.',
  },
];

export function createDefaultProviderConfig(
  type: TranslationProviderType,
): TranslationProviderConfig {
  switch (type) {
    case 'local_model':
      return {
        type: 'local_model',
        model_id: 'fugumt-en-ja-int8',
        device: 'auto',
        threads: null,
      };
    case 'openai_compatible':
      return {
        type: 'openai_compatible',
        base_url: 'http://localhost:11434/v1',
        model: 'qwen2.5:7b',
        timeout_ms: 15_000,
      };
    case 'deepl':
      return {
        type: 'deepl',
        use_free_endpoint: true,
        timeout_ms: 10_000,
      };
    case 'google_cloud':
      return {
        type: 'google_cloud',
        project_id: null,
        timeout_ms: 10_000,
      };
    case 'gas_webhook':
      return {
        type: 'gas_webhook',
        timeout_ms: 10_000,
      };
    case 'mock':
      return {
        type: 'mock',
        prefix: '[ja] ',
      };
  }
}
