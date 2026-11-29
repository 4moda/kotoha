import {
  useEffect,
  useLayoutEffect,
  useRef,
  useState,
  type CSSProperties,
  type MouseEvent,
  type ReactNode,
} from 'react';
import type { OverlayDisplayOptions, SubtitleEntry } from '../types/kotoha';
import {
  OVERLAY_FONT_STACKS,
  SUBTITLE_FADE_TRANSITION_MS,
  TOGGLE_LOCK_SHORTCUT_LABEL,
  outlineTextShadow,
} from './overlayStyle';

/** Identity of what an entry currently shows; a changed entry is shown again after a fade. */
function entryDisplayKey(entry: SubtitleEntry): string {
  return `${entry.utterance_id}:${entry.stage}:${entry.src_text}:${entry.translated_text ?? ''}`;
}

export interface SubtitleOverlayProps {
  entries: readonly SubtitleEntry[];
  options: OverlayDisplayOptions;
  /** `true` for the real transparent overlay window (no preview chrome). */
  frameless?: boolean;
  /**
   * Fade subtitles out after `options.fade_out_seconds` without new speech. Defaults to
   * `frameless`, so the settings preview stays readable.
   */
  autoFade?: boolean;
  /** Starts a native window drag while unlocked (Tauri only). */
  onStartDrag?: () => void;
}

function SpeakerName({ entry }: { entry: SubtitleEntry }) {
  return (
    <span
      className="speaker-name"
      data-testid={`speaker-name-${entry.utterance_id}`}
      style={{ color: entry.speaker_color || undefined }}
    >
      {entry.speaker_name}
    </span>
  );
}

function SubtitleLine({
  entry,
  showSource,
  showSpeaker,
}: {
  entry: SubtitleEntry;
  showSource: boolean;
  showSpeaker: boolean;
}) {
  const { stage } = entry;
  const translated = stage === 'translated' && entry.translated_text !== null;
  const speakerOnTarget = showSpeaker && !showSource;

  // The target slot stacks an invisible copy of the source text under the visible text, so the
  // space for the translation is reserved from the first interim result. When the translation
  // arrives it fills that space instead of pushing already-shown lines around.
  let target: ReactNode;
  let targetClass: string;
  if (translated) {
    target = entry.translated_text;
    targetClass = 'is-translated';
  } else if (stage === 'translation_failed') {
    if (showSource) {
      target = entry.failure_reason ? `翻訳失敗: ${entry.failure_reason}` : '翻訳失敗';
      targetClass = 'is-failed is-single-line';
    } else {
      target = `${entry.src_text}（翻訳失敗）`;
      targetClass = 'is-failed';
    }
  } else if (showSource) {
    target = '…';
    targetClass = 'is-waiting';
  } else {
    target = entry.src_text;
    targetClass = stage === 'interim' ? 'is-interim' : 'is-pending';
  }

  return (
    <li
      className={`subtitle-line stage-${stage}`}
      data-testid={`subtitle-entry-${entry.utterance_id}`}
      data-stage={stage}
    >
      {showSource && (
        <p
          className={`subtitle-source ${stage === 'interim' ? 'is-interim' : ''}`}
          data-testid={`subtitle-source-${entry.utterance_id}`}
        >
          {showSpeaker && <SpeakerName entry={entry} />}
          <span className="subtitle-source-text">{entry.src_text}</span>
        </p>
      )}
      <p className="subtitle-target" data-testid={`subtitle-target-${entry.utterance_id}`}>
        {/* Rendered through CSS `content: attr()`, so it is neither read out nor matched as text. */}
        <span
          className="subtitle-slot-ghost"
          aria-hidden="true"
          data-ghost={speakerOnTarget ? `${entry.speaker_name}\u2003${entry.src_text}` : entry.src_text}
        />
        <span
          className={`subtitle-slot-text ${targetClass}`}
          data-testid={`subtitle-text-${entry.utterance_id}`}
        >
          {speakerOnTarget && <SpeakerName entry={entry} />}
          {target}
        </span>
      </p>
    </li>
  );
}

export function SubtitleOverlay({
  entries,
  options,
  frameless = false,
  autoFade = frameless,
  onStartDrag,
}: SubtitleOverlayProps) {
  const maxLines = Math.max(1, options.max_lines);
  const fadeMs = Math.max(0, options.fade_out_seconds) * 1000;
  const fadeEnabled = autoFade && fadeMs > 0;

  // `fadingFor` / `hiddenKeys` are tied to the `entries` array they were computed for, so any new
  // speech (a new array) cancels the fade without a synchronous state reset.
  const [fadingFor, setFadingFor] = useState<readonly SubtitleEntry[] | null>(null);
  const [hiddenKeys, setHiddenKeys] = useState<ReadonlySet<string>>(() => new Set());

  useEffect(() => {
    if (!fadeEnabled || entries.length === 0) {
      return;
    }
    const fadeTimer = window.setTimeout(() => setFadingFor(entries), fadeMs);
    const hideTimer = window.setTimeout(() => {
      setHiddenKeys(new Set(entries.map(entryDisplayKey)));
    }, fadeMs + SUBTITLE_FADE_TRANSITION_MS);
    return () => {
      window.clearTimeout(fadeTimer);
      window.clearTimeout(hideTimer);
    };
  }, [entries, fadeEnabled, fadeMs]);

  const shownEntries = fadeEnabled
    ? entries.filter((entry) => !hiddenKeys.has(entryDisplayKey(entry)))
    : entries;
  // Every utterance takes at least one line, so `maxLines` utterances always fill the region;
  // the fixed-height region clips whatever does not fit (oldest lines, at the top).
  const visibleEntries = shownEntries.slice(-maxLines);
  const isIdle = fadeEnabled && fadingFor === entries;
  const unlocked = !options.locked;

  const regionRef = useRef<HTMLDivElement | null>(null);
  const listRef = useRef<HTMLUListElement | null>(null);

  // Fade the top edge only while older lines are actually being pushed out.
  useLayoutEffect(() => {
    const region = regionRef.current;
    const list = listRef.current;
    if (!region) return;
    const update = () => {
      const overflowing = list !== null && list.scrollHeight > region.clientHeight + 1;
      region.classList.toggle('is-overflowing', overflowing);
    };
    update();
    if (typeof ResizeObserver === 'undefined' || !list) return;
    const observer = new ResizeObserver(update);
    observer.observe(region);
    observer.observe(list);
    return () => observer.disconnect();
  });

  const style = {
    '--overlay-opacity': String(options.background_opacity),
    '--subtitle-font-size': `${options.font_size_px}px`,
    '--subtitle-line-height': String(options.line_height),
    '--subtitle-line-px': `${options.font_size_px * options.line_height}px`,
    '--subtitle-max-lines': String(maxLines),
    '--subtitle-font-family': OVERLAY_FONT_STACKS[options.font_family] ?? OVERLAY_FONT_STACKS.sans_serif,
    '--subtitle-font-weight': String(options.font_weight),
    '--subtitle-text-shadow': outlineTextShadow(options.outline_px),
  } as CSSProperties;

  const handleMouseDown = (event: MouseEvent<HTMLElement>) => {
    if (unlocked && onStartDrag && event.button === 0) {
      onStartDrag();
    }
  };

  return (
    <section
      className={[
        'subtitle-overlay',
        options.locked ? 'is-locked' : 'is-unlocked',
        frameless ? 'is-frameless' : '',
        isIdle ? 'is-idle' : '',
      ]
        .filter(Boolean)
        .join(' ')}
      aria-label="Live subtitle overlay"
      data-testid="subtitle-overlay"
      style={style}
      onMouseDown={frameless ? handleMouseDown : undefined}
      {...(frameless && unlocked ? { 'data-tauri-drag-region': '' } : {})}
    >
      {unlocked && (
        <div className="overlay-unlock-hint" data-testid="overlay-unlock-hint" aria-hidden="true">
          ドラッグで移動 · トレイ / {TOGGLE_LOCK_SHORTCUT_LABEL} でロック
        </div>
      )}
      <div className="subtitle-region" ref={regionRef} data-testid="subtitle-region">
        <ul
          className="subtitle-list"
          data-testid="subtitle-list"
          ref={listRef}
          aria-live="polite"
          aria-relevant="additions text"
          aria-label="字幕"
        >
          {visibleEntries.map((entry) => (
            <SubtitleLine
              key={entry.utterance_id}
              entry={entry}
              showSource={options.show_source_text}
              showSpeaker={options.show_speaker_name}
            />
          ))}
        </ul>
        {visibleEntries.length === 0 && !frameless && (
          <div className="overlay-empty" data-testid="overlay-empty-state">
            Waiting for voice chat utterances…
          </div>
        )}
      </div>
    </section>
  );
}
