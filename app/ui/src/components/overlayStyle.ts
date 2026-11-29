/** Overlay styling helpers shared by the overlay and the settings panel. */
import type { OverlayFontFamily } from '../types/kotoha';

/** Shortcut registered by Rust (`shortcut::TOGGLE_LOCK_SHORTCUT`), shown in hints only. */
export const TOGGLE_LOCK_SHORTCUT_LABEL = 'Ctrl+Alt+L';

/** Duration of the idle fade-out transition (keep in sync with `.subtitle-overlay.is-idle`). */
export const SUBTITLE_FADE_TRANSITION_MS = 800;

/** CSS font stacks for the Rust `OverlayFontFamily` presets (no free-form CSS reaches the page). */
export const OVERLAY_FONT_STACKS: Record<OverlayFontFamily, string> = {
  sans_serif:
    "system-ui, -apple-system, 'Segoe UI', 'Hiragino Sans', 'Noto Sans JP', 'Yu Gothic UI', Meiryo, sans-serif",
  serif: "'Hiragino Mincho ProN', 'Noto Serif JP', 'Yu Mincho', Georgia, 'Times New Roman', serif",
  rounded:
    "'M PLUS Rounded 1c', 'Hiragino Maru Gothic ProN', 'Arial Rounded MT Bold', 'Nunito', system-ui, sans-serif",
  monospace: "ui-monospace, 'SFMono-Regular', Menlo, Consolas, 'Noto Sans Mono CJK JP', monospace",
};

/**
 * `text-shadow` that draws an outline of `px` pixels (8 directions) plus a soft drop shadow, so
 * subtitles stay readable over any game background, even with a fully transparent overlay.
 */
export function outlineTextShadow(px: number): string {
  const soft = '0 1px 3px rgba(0, 0, 0, 0.9)';
  if (px <= 0) {
    return soft;
  }
  const rings: string[] = [];
  for (const [dx, dy] of [
    [-1, -1],
    [0, -1],
    [1, -1],
    [-1, 0],
    [1, 0],
    [-1, 1],
    [0, 1],
    [1, 1],
  ] as const) {
    rings.push(`${dx * px}px ${dy * px}px 0 rgba(0, 0, 0, 0.92)`);
  }
  return [...rings, soft].join(', ');
}
