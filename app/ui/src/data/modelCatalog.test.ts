import { describe, expect, it } from 'vitest';
import {
  BUNDLED_MODEL_CATALOG,
  BUNDLED_MODEL_CATALOG_MANIFEST,
  COMPUTE_DEVICES,
  PENDING_RELEASE_MANIFEST_SHA256,
  PROVIDER_METADATA,
  createDefaultProviderConfig,
  findModelProfile,
  hasPendingHashes,
} from './modelCatalog';
import * as catalogModule from './modelCatalog';

describe('modelCatalog', () => {
  it('no longer computes speaker colours in the UI (Rust sends speaker_color)', () => {
    expect('getDeterministicSpeakerColor' in catalogModule).toBe(false);
    expect('SPEAKER_COLOR_PALETTE' in catalogModule).toBe(false);
  });

  it('produces TranslationProviderConfig objects matching Rust serde schema', () => {
    expect(createDefaultProviderConfig('local_model')).toEqual({
      type: 'local_model',
      model_id: 'fugumt-en-ja-int8',
      device: 'auto',
      threads: null,
    });
    expect(createDefaultProviderConfig('openai_compatible')).toEqual({
      type: 'openai_compatible',
      base_url: 'http://localhost:11434/v1',
      model: 'qwen2.5:7b',
      timeout_ms: 15_000,
    });
    expect(createDefaultProviderConfig('deepl')).toEqual({
      type: 'deepl',
      use_free_endpoint: true,
      timeout_ms: 10_000,
    });
    expect(createDefaultProviderConfig('google_cloud')).toEqual({
      type: 'google_cloud',
      project_id: null,
      timeout_ms: 10_000,
    });
    expect(createDefaultProviderConfig('gas_webhook')).toEqual({
      type: 'gas_webhook',
      timeout_ms: 10_000,
    });
    expect(createDefaultProviderConfig('mock')).toEqual({
      type: 'mock',
      prefix: '[ja] ',
    });
  });

  it('reads the shared Rust manifest with license caution metadata and fallback lookup', () => {
    expect(BUNDLED_MODEL_CATALOG_MANIFEST.schema_version).toBe(1);
    expect(BUNDLED_MODEL_CATALOG.map((profile) => profile.model_id)).toEqual([
      'fugumt-en-ja-int8',
      'opus-mt-en-ja-int8',
      'nllb-200-distilled-600m-int8',
      'nllb-200-1.3b-fp16',
    ]);

    for (const profile of BUNDLED_MODEL_CATALOG) {
      expect(profile.backend).toBe('c_translate2');
      expect(profile.size_mb).toBeGreaterThan(0);
      expect(profile.supported_devices).toContain(profile.recommended_device);
      expect(profile.files.map((file) => file.path)).toContain('model.bin');
      for (const file of profile.files) {
        expect(file.url).toMatch(/^https:\/\//);
      }
    }

    const lookup = (id: string) => findModelProfile(BUNDLED_MODEL_CATALOG, id);
    expect(lookup('fugumt-en-ja-int8')?.license_caution).toBe('commercial_ok');
    expect(lookup('opus-mt-en-ja-int8')?.license_caution).toBe('commercial_ok');
    expect(lookup('nllb-200-distilled-600m-int8')?.license_caution).toBe('non_commercial');
    expect(lookup('nllb-200-1.3b-fp16')?.license_caution).toBe('non_commercial');

    // Unknown model ID falls back to the first profile; an empty catalog has none.
    expect(lookup('unknown-model-id')?.model_id).toBe('fugumt-en-ja-int8');
    expect(findModelProfile([], 'fugumt-en-ja-int8')).toBeUndefined();
  });

  it('flags catalog entries whose SHA-256 is still pending (owner action, #68)', () => {
    for (const profile of BUNDLED_MODEL_CATALOG) {
      expect(hasPendingHashes(profile)).toBe(true);
    }
    const [first] = BUNDLED_MODEL_CATALOG;
    const pinned = {
      ...first!,
      files: first!.files.map((file) => ({ ...file, sha256: 'a'.repeat(64), size_bytes: 1 })),
    };
    expect(hasPendingHashes(pinned)).toBe(false);
    expect(PENDING_RELEASE_MANIFEST_SHA256).toBe('pending-release-manifest');
  });

  it('defines all compute devices and all 6 translation providers', () => {
    expect(COMPUTE_DEVICES.map((d) => d.value)).toEqual(['auto', 'cpu', 'cuda', 'metal']);
    expect(PROVIDER_METADATA.map((p) => p.type)).toEqual([
      'local_model',
      'openai_compatible',
      'deepl',
      'google_cloud',
      'gas_webhook',
      'mock',
    ]);
  });
});
