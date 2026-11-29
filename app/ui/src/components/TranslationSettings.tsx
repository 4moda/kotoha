import { useState } from 'react';
import {
  COMPUTE_DEVICES,
  PROVIDER_METADATA,
  createDefaultProviderConfig,
  findModelProfile,
  hasPendingHashes,
} from '../data/modelCatalog';
import type {
  ComputeDevice,
  GlossarySettingsState,
  ModelProfile,
  OverlayDisplayOptions,
  OverlayFontFamily,
  ProviderSecretKind,
  SecretStatus,
  TranslationProviderConfig,
  TranslationProviderType,
  TranslatorStatus,
} from '../types/kotoha';
import { TOGGLE_LOCK_SHORTCUT_LABEL } from './overlayStyle';

const FONT_FAMILY_OPTIONS: ReadonlyArray<{ value: OverlayFontFamily; label: string }> = [
  { value: 'sans_serif', label: 'Sans-serif (ゴシック)' },
  { value: 'serif', label: 'Serif (明朝)' },
  { value: 'rounded', label: 'Rounded (丸ゴシック)' },
  { value: 'monospace', label: 'Monospace' },
];

export interface TranslationSettingsProps {
  srcLang: string;
  tgtLang: string;
  provider: TranslationProviderConfig;
  /** Selectable local models (from the Rust snapshot's `model_catalog`). */
  modelCatalog: readonly ModelProfile[];
  secrets: SecretStatus;
  /** `error` means a placeholder translator is active instead of the configured provider. */
  translatorStatus?: TranslatorStatus;
  /** Shown when the settings file was unusable and defaults were loaded. */
  settingsNotice?: string | null;
  onDismissSettingsNotice?: () => void;
  overlayOptions: OverlayDisplayOptions;
  glossarySettings: GlossarySettingsState;
  onChangeLanguages: (srcLang: string, tgtLang: string) => void;
  onChangeProvider: (config: TranslationProviderConfig) => void;
  /** Write-only: resolves once stored. Rejects (after reporting) if it could not be stored. */
  onSetSecret: (kind: ProviderSecretKind, value: string) => Promise<void>;
  onClearSecret: (kind: ProviderSecretKind) => Promise<void>;
  onChangeOverlayOptions: (options: OverlayDisplayOptions) => void;
  onChangeGlossarySettings: (next: {
    enabled_profiles: string[];
    hotwords_score: number;
  }) => void;
}

const LANGUAGE_OPTIONS = [
  { code: 'en', label: 'English (en)' },
  { code: 'ja', label: 'Japanese (ja)' },
  { code: 'zh', label: 'Chinese (zh)' },
  { code: 'ko', label: 'Korean (ko)' },
] as const;

interface SecretFieldProps {
  id: string;
  label: string;
  kind: ProviderSecretKind;
  configured: boolean;
  placeholder?: string;
  onSet: (kind: ProviderSecretKind, value: string) => Promise<void>;
  onClear: (kind: ProviderSecretKind) => Promise<void>;
}

/** Write-only secret input: the stored value is never shown, only a configured badge. */
function SecretField({
  id,
  label,
  kind,
  configured,
  placeholder,
  onSet,
  onClear,
}: SecretFieldProps) {
  const [draft, setDraft] = useState('');
  const [busy, setBusy] = useState(false);

  const run = async (action: () => Promise<void>, clearDraft: boolean) => {
    setBusy(true);
    try {
      await action();
      if (clearDraft) {
        setDraft('');
      }
    } catch {
      // The caller already reported the error; keep the draft so the user can retry.
    } finally {
      setBusy(false);
    }
  };

  return (
    <div className="field secret-field" data-testid={`secret-field-${kind}`}>
      <label className="field-label" htmlFor={id}>
        {label}
      </label>
      <div className="secret-field-row">
        <input
          id={id}
          type="password"
          autoComplete="off"
          value={draft}
          placeholder={placeholder}
          onChange={(e) => setDraft(e.target.value)}
        />
        <button
          type="button"
          className="secret-field-button"
          data-testid={`secret-set-${kind}`}
          aria-label={`Set ${label}`}
          disabled={busy || draft.trim() === ''}
          onClick={() => void run(() => onSet(kind, draft), true)}
        >
          設定
        </button>
        <button
          type="button"
          className="secret-field-button"
          data-testid={`secret-clear-${kind}`}
          aria-label={`Clear ${label}`}
          disabled={busy || !configured}
          onClick={() => void run(() => onClear(kind), false)}
        >
          削除
        </button>
        <span
          className={`secret-badge ${configured ? 'is-configured' : ''}`}
          data-testid={`secret-badge-${kind}`}
        >
          {configured ? '設定済み' : '未設定'}
        </span>
      </div>
    </div>
  );
}

export function TranslationSettings({
  srcLang,
  tgtLang,
  provider,
  modelCatalog,
  secrets,
  translatorStatus,
  settingsNotice,
  onDismissSettingsNotice,
  overlayOptions,
  glossarySettings,
  onChangeLanguages,
  onChangeProvider,
  onSetSecret,
  onClearSecret,
  onChangeOverlayOptions,
  onChangeGlossarySettings,
}: TranslationSettingsProps) {
  const setOverlay = (patch: Partial<OverlayDisplayOptions>) =>
    onChangeOverlayOptions({ ...overlayOptions, ...patch });

  const handleProviderSelect = (nextType: TranslationProviderType) => {
    if (nextType !== provider.type) {
      onChangeProvider(createDefaultProviderConfig(nextType));
    }
  };

  const handleToggleGlossaryProfile = (profileName: string, checked: boolean) => {
    const current = glossarySettings.enabled_profiles;
    const nextProfiles = checked
      ? current.includes(profileName)
        ? current
        : [...current, profileName]
      : current.filter((name) => name !== profileName);

    onChangeGlossarySettings({
      enabled_profiles: nextProfiles,
      hotwords_score: glossarySettings.hotwords_score,
    });
  };

  const selectedModel =
    provider.type === 'local_model'
      ? findModelProfile(modelCatalog, provider.model_id)
      : undefined;

  return (
    <section
      className="settings-panel"
      aria-label="Translation and overlay settings"
      data-testid="translation-settings"
    >
      {settingsNotice && (
        <div className="app-error-banner" data-testid="settings-notice" role="alert">
          <span className="app-error-message">{settingsNotice}</span>
          {onDismissSettingsNotice && (
            <button
              type="button"
              className="btn btn-subtle btn-compact"
              data-testid="dismiss-settings-notice-btn"
              onClick={onDismissSettingsNotice}
            >
              Dismiss
            </button>
          )}
        </div>
      )}
      {translatorStatus?.state === 'error' && (
        <div className="app-error-banner" data-testid="translator-status-error" role="alert">
          <span className="app-error-message">{translatorStatus.reason}</span>
        </div>
      )}
      <div className="settings-section">
        <h2 className="section-title">Language Pair</h2>
        <div className="field-grid two-col">
          <label className="field">
            <span className="field-label">Source Language (`src_lang`)</span>
            <select
              id="src-lang-select"
              value={srcLang}
              onChange={(e) => onChangeLanguages(e.target.value, tgtLang)}
            >
              {LANGUAGE_OPTIONS.map((lang) => (
                <option key={lang.code} value={lang.code}>
                  {lang.label}
                </option>
              ))}
            </select>
          </label>
          <label className="field">
            <span className="field-label">Target Language (`tgt_lang`)</span>
            <select
              id="tgt-lang-select"
              value={tgtLang}
              onChange={(e) => onChangeLanguages(srcLang, e.target.value)}
            >
              {LANGUAGE_OPTIONS.map((lang) => (
                <option key={lang.code} value={lang.code}>
                  {lang.label}
                </option>
              ))}
            </select>
          </label>
        </div>
      </div>

      <div className="settings-section">
        <h2 className="section-title">Translation Provider</h2>
        <div className="provider-tabs" role="radiogroup" aria-label="Translation Provider">
          {PROVIDER_METADATA.map((item) => {
            const active = provider.type === item.type;
            return (
              <button
                key={item.type}
                type="button"
                id={`provider-tab-${item.type}`}
                data-testid={`provider-tab-${item.type}`}
                role="radio"
                aria-checked={active}
                className={`provider-tab ${active ? 'is-active' : ''}`}
                onClick={() => handleProviderSelect(item.type)}
              >
                <span className="provider-tab-title">{item.label}</span>
                <span className="provider-tab-badge">{item.badge}</span>
              </button>
            );
          })}
        </div>

        <p className="provider-description">
          {PROVIDER_METADATA.find((p) => p.type === provider.type)?.description}
        </p>

        {provider.type === 'local_model' && selectedModel && (
          <div className="provider-config" data-testid="config-local-model">
            <div className="field-grid two-col">
              <label className="field">
                <span className="field-label">Model Profile</span>
                <select
                  id="local-model-select"
                  data-testid="local-model-select"
                  value={provider.model_id}
                  onChange={(e) => {
                    const nextProfile = findModelProfile(modelCatalog, e.target.value);
                    if (!nextProfile) return;
                    onChangeProvider({
                      ...provider,
                      model_id: nextProfile.model_id,
                    });
                  }}
                >
                  {modelCatalog.map((profile) => (
                    <option key={profile.model_id} value={profile.model_id}>
                      {profile.display_name} ({profile.size_mb} MB · {profile.license})
                    </option>
                  ))}
                </select>
              </label>

              <label className="field">
                <span className="field-label">Compute Device</span>
                <select
                  id="compute-device-select"
                  data-testid="compute-device-select"
                  value={provider.device}
                  onChange={(e) =>
                    onChangeProvider({
                      ...provider,
                      device: e.target.value as ComputeDevice,
                    })
                  }
                >
                  {COMPUTE_DEVICES.map((dev) => (
                    <option key={dev.value} value={dev.value}>
                      {dev.label} — {dev.hint}
                    </option>
                  ))}
                </select>
              </label>
            </div>

            <label className="field">
              <span className="field-label">Worker Threads (empty / 0 = Auto)</span>
              <input
                id="local-threads-input"
                type="number"
                min={0}
                max={64}
                value={provider.threads ?? ''}
                placeholder="Auto"
                onChange={(e) => {
                  const raw = e.target.value.trim();
                  const parsed = raw === '' ? null : Math.max(0, Number(raw) || 0);
                  onChangeProvider({
                    ...provider,
                    threads: parsed === 0 ? null : parsed,
                  });
                }}
              />
            </label>

            <div className="model-meta-card" data-testid="selected-model-meta">
              <div className="model-meta-header">
                <strong>{selectedModel.display_name}</strong>
                <span
                  className={`license-pill ${
                    selectedModel.license_caution === 'non_commercial'
                      ? 'is-caution'
                      : 'is-ok'
                  }`}
                  data-testid="model-license-badge"
                >
                  {selectedModel.license}
                </span>
              </div>
              <p className="model-meta-summary">{selectedModel.summary}</p>
              <dl className="model-meta-specs">
                <div>
                  <dt>Model ID</dt>
                  <dd>
                    <code>{selectedModel.model_id}</code>
                  </dd>
                </div>
                <div>
                  <dt>Size</dt>
                  <dd data-testid="model-size-value">
                    {selectedModel.size_mb >= 1000
                      ? `${(selectedModel.size_mb / 1000).toFixed(1)} GB`
                      : `${selectedModel.size_mb} MB`}
                  </dd>
                </div>
                <div>
                  <dt>Recommended</dt>
                  <dd>{selectedModel.recommended_device.toUpperCase()}</dd>
                </div>
                <div>
                  <dt>Precision</dt>
                  <dd>{selectedModel.compute_type}</dd>
                </div>
                <div>
                  <dt>SHA-256</dt>
                  <dd data-testid="model-integrity-value">
                    {hasPendingHashes(selectedModel)
                      ? 'Pending release manifest'
                      : `Pinned (${selectedModel.files.length} files)`}
                  </dd>
                </div>
              </dl>
              {hasPendingHashes(selectedModel) && (
                <p className="caution-notice" data-testid="pending-sha256-warning">
                  このモデルの SHA-256 はまだ確定していません。検証できないため、既定ではダウンロード・読み込みを拒否します。
                </p>
              )}
              {selectedModel.license_caution === 'non_commercial' && (
                <p className="caution-notice" data-testid="non-commercial-warning">
                  Non-Commercial Notice: {selectedModel.license} prohibits commercial use.
                  Kotoha downloads this model separately on demand.
                </p>
              )}
            </div>
          </div>
        )}

        {provider.type === 'openai_compatible' && (
          <div className="provider-config" data-testid="config-openai-compatible">
            <div className="field-grid two-col">
              <label className="field">
                <span className="field-label">Base URL</span>
                <input
                  id="openai-base-url"
                  type="url"
                  value={provider.base_url}
                  placeholder="https://api.openai.com/v1 or http://localhost:11434/v1"
                  onChange={(e) =>
                    onChangeProvider({ ...provider, base_url: e.target.value })
                  }
                />
              </label>
              <label className="field">
                <span className="field-label">Model Name</span>
                <input
                  id="openai-model-name"
                  type="text"
                  value={provider.model}
                  placeholder="gpt-4o-mini / qwen2.5:7b"
                  onChange={(e) =>
                    onChangeProvider({ ...provider, model: e.target.value })
                  }
                />
              </label>
            </div>
            <div className="field-grid two-col">
              <SecretField
                id="openai-api-key"
                label="API Key (Optional for Local Ollama)"
                kind="open_ai_api_key"
                configured={secrets.openai_api_key}
                placeholder="Stored in OS keychain at runtime"
                onSet={onSetSecret}
                onClear={onClearSecret}
              />
              <label className="field">
                <span className="field-label">Request Timeout (ms)</span>
                <input
                  id="openai-timeout-ms"
                  type="number"
                  min={500}
                  max={60000}
                  value={provider.timeout_ms}
                  onChange={(e) =>
                    onChangeProvider({
                      ...provider,
                      timeout_ms: Math.max(500, Number(e.target.value) || 15_000),
                    })
                  }
                />
              </label>
            </div>
          </div>
        )}

        {provider.type === 'deepl' && (
          <div className="provider-config" data-testid="config-deepl">
            <div className="field-grid two-col">
              <label className="field">
                <span className="field-label">DeepL Endpoint Tier</span>
                <select
                  id="deepl-plan-select"
                  value={provider.use_free_endpoint ? 'free' : 'pro'}
                  onChange={(e) =>
                    onChangeProvider({
                      ...provider,
                      use_free_endpoint: e.target.value === 'free',
                    })
                  }
                >
                  <option value="free">Free (api-free.deepl.com)</option>
                  <option value="pro">Pro (api.deepl.com)</option>
                </select>
              </label>
              <label className="field">
                <span className="field-label">Request Timeout (ms)</span>
                <input
                  id="deepl-timeout-ms"
                  type="number"
                  min={500}
                  max={60000}
                  value={provider.timeout_ms}
                  onChange={(e) =>
                    onChangeProvider({
                      ...provider,
                      timeout_ms: Math.max(500, Number(e.target.value) || 10_000),
                    })
                  }
                />
              </label>
            </div>
            <SecretField
                id="deepl-api-key"
                label="DeepL API Key"
                kind="deep_l_api_key"
                configured={secrets.deepl_api_key}
                placeholder="xxxxxxxx-xxxx-xxxx-xxxx-xxxxxxxxxxxx:fx"
                onSet={onSetSecret}
                onClear={onClearSecret}
              />
          </div>
        )}

        {provider.type === 'google_cloud' && (
          <div className="provider-config" data-testid="config-google-cloud">
            <div className="field-grid two-col">
              <label className="field">
                <span className="field-label">GCP Project ID (Optional, v3 only)</span>
                <input
                  id="google-project-id"
                  type="text"
                  value={provider.project_id ?? ''}
                  placeholder="my-gcp-project (leave blank for v2)"
                  onChange={(e) =>
                    onChangeProvider({
                      ...provider,
                      project_id: e.target.value === '' ? null : e.target.value,
                    })
                  }
                />
              </label>
              <label className="field">
                <span className="field-label">Request Timeout (ms)</span>
                <input
                  id="google-timeout-ms"
                  type="number"
                  min={500}
                  max={60000}
                  value={provider.timeout_ms}
                  onChange={(e) =>
                    onChangeProvider({
                      ...provider,
                      timeout_ms: Math.max(500, Number(e.target.value) || 10_000),
                    })
                  }
                />
              </label>
            </div>
            <SecretField
                id="google-api-key"
                label="Google Cloud API Key"
                kind="google_cloud_api_key"
                configured={secrets.google_cloud_api_key}
                placeholder="AIza..."
                onSet={onSetSecret}
                onClear={onClearSecret}
              />
          </div>
        )}

        {provider.type === 'gas_webhook' && (
          <div className="provider-config" data-testid="config-gas-webhook">
            <SecretField
                id="gas-endpoint-url"
                label="GAS Web App / HTTP Proxy URL"
                kind="gas_endpoint_url"
                configured={secrets.gas_endpoint_url}
                placeholder="https://script.google.com/macros/s/.../exec"
                onSet={onSetSecret}
                onClear={onClearSecret}
              />
            <div className="field-grid two-col">
              <SecretField
                id="gas-bearer-token"
                label="Bearer Token (Optional)"
                kind="gas_bearer_token"
                configured={secrets.gas_bearer_token}
                placeholder="Optional shared secret"
                onSet={onSetSecret}
                onClear={onClearSecret}
              />
              <label className="field">
                <span className="field-label">Request Timeout (ms)</span>
                <input
                  id="gas-timeout-ms"
                  type="number"
                  min={500}
                  max={60000}
                  value={provider.timeout_ms}
                  onChange={(e) =>
                    onChangeProvider({
                      ...provider,
                      timeout_ms: Math.max(500, Number(e.target.value) || 10_000),
                    })
                  }
                />
              </label>
            </div>
          </div>
        )}

        {provider.type === 'mock' && (
          <div className="provider-config" data-testid="config-mock">
            <label className="field">
              <span className="field-label">Output Prefix</span>
              <input
                id="mock-prefix-input"
                type="text"
                value={provider.prefix}
                placeholder="[ja] "
                onChange={(e) =>
                  onChangeProvider({
                    ...provider,
                    prefix: e.target.value,
                  })
                }
              />
            </label>
          </div>
        )}
      </div>

      <div className="settings-section" data-testid="glossary-hotwords-section">
        <div className="section-header-row">
          <div>
            <h2 className="section-title">汎用カスタム辞書 (TOML Glossary) &amp; STT Hotwords</h2>
            <p className="provider-description">
              有効化した TOML 辞書の <code>[terms]</code> が STT Hotwords と翻訳辞書を単一ソースとして駆動します。
            </p>
          </div>
          {glossarySettings.glossary_dir && (
            <code className="glossary-dir-badge">{glossarySettings.glossary_dir}</code>
          )}
        </div>

        <div className="glossary-profile-list" data-testid="glossary-profile-list">
          {glossarySettings.profiles.length === 0 ? (
            <p className="provider-description" data-testid="glossary-empty-notice">
              読み込まれた TOML プロファイルがありません。
            </p>
          ) : (
            glossarySettings.profiles.map((profile) => {
              const checked = glossarySettings.enabled_profiles.includes(profile.name);
              return (
                <label
                  key={profile.id}
                  className={`glossary-profile-row ${checked ? 'is-enabled' : ''}`}
                  data-testid={`glossary-profile-${profile.id}`}
                >
                  <div className="glossary-profile-main">
                    <input
                      type="checkbox"
                      id={`glossary-toggle-${profile.id}`}
                      data-testid={`glossary-toggle-${profile.id}`}
                      checked={checked}
                      onChange={(e) =>
                        handleToggleGlossaryProfile(profile.name, e.target.checked)
                      }
                    />
                    <span className="glossary-profile-name">{profile.name}</span>
                  </div>
                  <div className="glossary-profile-meta">
                    <span className="glossary-lang-pill">
                      {profile.src_lang} -&gt; {profile.tgt_lang}
                    </span>
                    <span className="glossary-term-count">{profile.term_count} terms</span>
                  </div>
                </label>
              );
            })
          )}
        </div>

        <label className="field">
          <span className="field-label" data-testid="hotwords-score-label">
            STT Hotwords Boost Score (hotwords_score: {glossarySettings.hotwords_score.toFixed(1)})
          </span>
          <input
            id="hotwords-score-slider"
            data-testid="hotwords-score-slider"
            type="range"
            min={0.5}
            max={3.0}
            step={0.1}
            value={glossarySettings.hotwords_score}
            onChange={(e) =>
              onChangeGlossarySettings({
                enabled_profiles: glossarySettings.enabled_profiles,
                hotwords_score: Number(e.target.value),
              })
            }
          />
          <span className="field-hint">
            推奨範囲: 0.5 〜 3.0（デフォルト 1.5。高すぎると一般語への誤反応が増えます）
          </span>
        </label>
      </div>

      <div className="settings-section" data-testid="overlay-appearance-section">
        <h2 className="section-title">Overlay Appearance</h2>
        <div className="field-grid two-col">
          <label className="field">
            <span className="field-label">Max Visible Lines ({overlayOptions.max_lines})</span>
            <input
              id="overlay-max-lines"
              data-testid="overlay-max-lines"
              type="range"
              min={1}
              max={10}
              value={overlayOptions.max_lines}
              onChange={(e) => setOverlay({ max_lines: Number(e.target.value) })}
            />
            <span className="field-hint">
              折り返しを含めた実際の行数です。オーバーレイの高さはこの行数で固定されます。
            </span>
          </label>
          <label className="field">
            <span className="field-label">
              Font Size ({overlayOptions.font_size_px}px)
            </span>
            <input
              id="overlay-font-size"
              data-testid="overlay-font-size"
              type="range"
              min={12}
              max={48}
              value={overlayOptions.font_size_px}
              onChange={(e) => setOverlay({ font_size_px: Number(e.target.value) })}
            />
          </label>
          <label className="field">
            <span className="field-label">Font Family</span>
            <select
              id="overlay-font-family"
              data-testid="overlay-font-family"
              value={overlayOptions.font_family}
              onChange={(e) =>
                setOverlay({ font_family: e.target.value as OverlayFontFamily })
              }
            >
              {FONT_FAMILY_OPTIONS.map((option) => (
                <option key={option.value} value={option.value}>
                  {option.label}
                </option>
              ))}
            </select>
          </label>
          <label className="field">
            <span className="field-label">Font Weight ({overlayOptions.font_weight})</span>
            <input
              id="overlay-font-weight"
              data-testid="overlay-font-weight"
              type="range"
              min={100}
              max={900}
              step={100}
              value={overlayOptions.font_weight}
              onChange={(e) => setOverlay({ font_weight: Number(e.target.value) })}
            />
          </label>
          <label className="field">
            <span className="field-label">
              Line Height ({overlayOptions.line_height.toFixed(2)})
            </span>
            <input
              id="overlay-line-height"
              data-testid="overlay-line-height"
              type="range"
              min={1}
              max={2.5}
              step={0.05}
              value={overlayOptions.line_height}
              onChange={(e) => setOverlay({ line_height: Number(e.target.value) })}
            />
          </label>
          <label className="field">
            <span className="field-label">
              Text Outline ({overlayOptions.outline_px === 0 ? 'shadow only' : `${overlayOptions.outline_px}px`})
            </span>
            <input
              id="overlay-outline"
              data-testid="overlay-outline"
              type="range"
              min={0}
              max={6}
              value={overlayOptions.outline_px}
              onChange={(e) => setOverlay({ outline_px: Number(e.target.value) })}
            />
          </label>
          <label className="field">
            <span className="field-label">
              Background Opacity ({Math.round(overlayOptions.background_opacity * 100)}%)
            </span>
            <input
              id="overlay-background-opacity"
              data-testid="overlay-background-opacity"
              type="range"
              min={0}
              max={1}
              step={0.05}
              value={overlayOptions.background_opacity}
              onChange={(e) => setOverlay({ background_opacity: Number(e.target.value) })}
            />
          </label>
          <label className="field">
            <span className="field-label">
              Display Duration (
              {overlayOptions.fade_out_seconds === 0
                ? 'never fade'
                : `fade after ${overlayOptions.fade_out_seconds}s`}
              )
            </span>
            <input
              id="overlay-fade-out-seconds"
              data-testid="overlay-fade-out-seconds"
              type="range"
              min={0}
              max={60}
              value={overlayOptions.fade_out_seconds}
              onChange={(e) => setOverlay({ fade_out_seconds: Number(e.target.value) })}
            />
            <span className="field-hint">
              新しい発話がない状態がこの秒数続くと字幕をフェードアウトします（0 で常に表示）。
            </span>
          </label>
        </div>
        <div className="toggle-row">
          <label className="checkbox-field">
            <input
              id="show-source-text-checkbox"
              type="checkbox"
              checked={overlayOptions.show_source_text}
              onChange={(e) => setOverlay({ show_source_text: e.target.checked })}
            />
            <span>Show original source text above translated subtitle</span>
          </label>
          <label className="checkbox-field">
            <input
              id="show-speaker-name-checkbox"
              type="checkbox"
              checked={overlayOptions.show_speaker_name}
              onChange={(e) => setOverlay({ show_speaker_name: e.target.checked })}
            />
            <span>Show speaker name</span>
          </label>
          <label className="checkbox-field">
            <input
              id="lock-overlay-checkbox"
              type="checkbox"
              checked={overlayOptions.locked}
              onChange={(e) => setOverlay({ locked: e.target.checked })}
            />
            <span>Lock overlay for mouse click-through</span>
          </label>
        </div>
        <p className="field-hint" data-testid="overlay-lock-shortcut-hint">
          ロックの切り替えはトレイメニューまたは {TOGGLE_LOCK_SHORTCUT_LABEL}（macOS は ⌘+Option+L）でも行えます。
        </p>
      </div>
    </section>
  );
}
