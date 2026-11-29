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

  // While the translation is pending (source shown), the target slot reserves as many lines as
  // the source has: an invisible copy of the source at the source font size shares the grid cell
  // with the "…" placeholder. EN→JA translations usually fill about the same number of lines, so
  // the arrival is typically movement-free. Once the translation arrives the reservation is
  // dropped (no blank lines remain); a shorter translation settles once, a longer one grows.
  // The overlay caps the reservation so the newest speaker line always stays inside the region.
  let target: ReactNode;
  let targetClass: string;
  let reserve = false;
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
    reserve = true;
  } else {
    // Source hidden: the source is shown in place until the translation replaces it.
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
        {reserve && (
          // Rendered through CSS `content: attr()` (speaker in ::before, text in ::after, styled
          // like the source line), so it is neither read out nor matched as text.
          <span
            className="subtitle-slot-ghost"
            aria-hidden="true"
            data-ghost={entry.src_text}
            {...(showSpeaker ? { 'data-speaker': entry.speaker_name } : {})}
            data-testid={`subtitle-reserve-${entry.utterance_id}`}
          />
        )}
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

  // `fadingFor` is the `entries` array whose fade-out has started: any new speech (a new array)
  // cancels it without a synchronous state reset. Once a fade-out has started it always
  // completes, and faded subtitles stay hidden whatever the settings later say: only new speech
  // is shown again. Settings changes before the fade-out apply relative to the last speech.
  const [fadingFor, setFadingFor] = useState<readonly SubtitleEntry[] | null>(null);
  const [hiddenKeys, setHiddenKeys] = useState<ReadonlySet<string>>(() => new Set());
  const lastSpeechRef = useRef<{ entries: readonly SubtitleEntry[]; at: number } | null>(null);

  const shownEntries = entries.filter((entry) => !hiddenKeys.has(entryDisplayKey(entry)));
  // Every utterance takes at least one line, so `maxLines` utterances always fill the region;
  // the fixed-height region clips whatever does not fit (oldest lines, at the top).
  const visibleEntries = shownEntries.slice(-maxLines);
  const isFading = fadingFor === entries;
  const unlocked = !options.locked;
  const isEmpty = visibleEntries.length === 0;

  useEffect(() => {
    if (lastSpeechRef.current?.entries !== entries) {
      lastSpeechRef.current = { entries, at: Date.now() };
    }
    if (isFading || !fadeEnabled || shownEntries.length === 0) {
      return;
    }
    const remaining = lastSpeechRef.current.at + fadeMs - Date.now();
    const timer = window.setTimeout(() => setFadingFor(entries), Math.max(0, remaining));
    return () => window.clearTimeout(timer);
  }, [entries, fadeEnabled, fadeMs, isFading, shownEntries.length]);

  useEffect(() => {
    if (!isFading) {
      return;
    }
    const timer = window.setTimeout(() => {
      setHiddenKeys(new Set(entries.map(entryDisplayKey)));
    }, SUBTITLE_FADE_TRANSITION_MS);
    return () => window.clearTimeout(timer);
  }, [entries, isFading]);

  const regionRef = useRef<HTMLDivElement | null>(null);
  const listRef = useRef<HTMLUListElement | null>(null);

  // Measured layout fix-ups (no React state, so no extra renders):
  // - cap each pending reservation so source + reservation fit in the region;
  // - if the newest utterance alone is taller than the region, align its top with the region
  //   top (its speaker and first line stay visible; the overflow goes below instead);
  // - fade the top edge only while older lines are actually being pushed out.
  useLayoutEffect(() => {
    const region = regionRef.current;
    const list = listRef.current;
    if (!region || !list) return;
    const update = () => {
      const regionHeight = region.clientHeight;
      const linePx = parseFloat(getComputedStyle(region).lineHeight) || 1;
      for (const ghost of list.querySelectorAll<HTMLElement>('.subtitle-slot-ghost')) {
        const source = ghost.closest('li')?.querySelector<HTMLElement>('.subtitle-source');
        const free = regionHeight - (source?.offsetHeight ?? 0);
        const lines = Math.max(1, Math.floor((free + 0.5) / linePx));
        const cap = `${lines * linePx}px`;
        if (ghost.style.maxHeight !== cap) ghost.style.maxHeight = cap;
      }
      // The newest utterance taller than the region: while it is pending, show its start
      // (speaker + first source line); once translated, keep the default bottom alignment so the
      // end of the translation is visible (its start is clipped / faded at the top instead).
      const newest = list.lastElementChild as HTMLElement | null;
      const stage = newest?.dataset.stage;
      const pending = stage === 'interim' || stage === 'final_pending_translation';
      const excess = newest && pending ? newest.offsetHeight - regionHeight : 0;
      const margin = excess > 0.5 ? `${-excess}px` : '';
      if (list.style.marginBottom !== margin) list.style.marginBottom = margin;
      // Fade the top edge only when something is cut there, and never when the newest utterance
      // starts exactly at the region top (its speaker line must stay at full strength).
      const newestTop = newest
        ? newest.getBoundingClientRect().top - region.getBoundingClientRect().top
        : 0;
      const cutAtTop = list.offsetHeight - (excess > 0.5 ? excess : 0) > regionHeight + 1;
      region.classList.toggle('is-overflowing', cutAtTop && Math.abs(newestTop) > 0.5);
    };
    update();
    if (typeof ResizeObserver === 'undefined') return;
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
        isFading ? 'is-idle' : '',
        isEmpty ? 'is-empty' : '',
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
