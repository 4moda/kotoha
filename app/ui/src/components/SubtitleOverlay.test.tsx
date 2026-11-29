import { act, fireEvent, render, screen, within } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import type { OverlayDisplayOptions, SubtitleEntry } from '../types/kotoha';
import { OVERLAY_FONT_STACKS, SUBTITLE_FADE_TRANSITION_MS, outlineTextShadow } from './overlayStyle';
import { SubtitleOverlay } from './SubtitleOverlay';

const baseOptions: OverlayDisplayOptions = {
  max_lines: 4,
  show_source_text: true,
  show_speaker_name: true,
  locked: true,
  font_size_px: 20,
  font_family: 'sans_serif',
  font_weight: 600,
  line_height: 1.5,
  outline_px: 2,
  background_opacity: 0.78,
  fade_out_seconds: 8,
};

const sampleEntries: SubtitleEntry[] = [
  {
    utterance_id: 101,
    speaker_key: { source: 'mumble', user_id: 12 },
    speaker_name: 'Alex',
    speaker_color: '#38BDF8',
    src_text: 'Push mid together in ten seconds, watch the flank.',
    translated_text: '10秒後に一緒にミッドを押し上げよう、横からの奇襲に注意して。',
    stage: 'translated',
    timestamp_ms: 1700000001000,
  },
  {
    utterance_id: 102,
    speaker_key: { source: 'mumble', user_id: 27 },
    speaker_name: 'Mina',
    speaker_color: '#FBBF24',
    src_text: 'Copy that, smoking stairs now and rotating behind you.',
    translated_text: null,
    stage: 'final_pending_translation',
    timestamp_ms: 1700000002400,
  },
  {
    utterance_id: 103,
    speaker_key: { source: 'mumble', user_id: 41 },
    speaker_name: 'Ren',
    speaker_color: '#34D399',
    src_text: 'Hold on, reloading my...',
    translated_text: null,
    stage: 'interim',
    timestamp_ms: 1700000003100,
  },
];

afterEach(() => {
  vi.useRealTimers();
});

describe('SubtitleOverlay', () => {
  it('shows only speaker name, source and translation (no developer badges or buttons)', () => {
    render(<SubtitleOverlay entries={sampleEntries} options={baseOptions} />);

    const overlay = screen.getByTestId('subtitle-overlay');
    const translated = screen.getByTestId('subtitle-entry-101');
    expect(translated).toHaveAttribute('data-stage', 'translated');
    expect(screen.getByTestId('subtitle-text-101')).toHaveTextContent(
      '10秒後に一緒にミッドを押し上げよう、横からの奇襲に注意して。',
    );
    expect(screen.getByTestId('subtitle-source-101')).toHaveTextContent(
      'Push mid together in ten seconds, watch the flank.',
    );

    // Colours come verbatim from `speaker_color` (computed by Rust); the UI never derives them.
    expect(screen.getByTestId('speaker-name-101')).toHaveTextContent('Alex');
    expect(screen.getByTestId('speaker-name-101')).toHaveStyle({ color: '#38BDF8' });
    expect(screen.getByTestId('speaker-name-103')).toHaveStyle({ color: '#34D399' });

    expect(within(overlay).queryAllByRole('button')).toHaveLength(0);
    for (const devText of [
      'Interim STT',
      'Translating…',
      'Translated',
      'Click-Through Locked',
      'Unlock Position',
      'mumble#12',
      /\d+\/\d+ lines/,
    ]) {
      expect(within(overlay).queryByText(devText)).not.toBeInTheDocument();
    }
  });

  it('expresses stages through text style only', () => {
    render(<SubtitleOverlay entries={sampleEntries} options={baseOptions} />);

    expect(screen.getByTestId('subtitle-source-103')).toHaveClass('is-interim');
    expect(screen.getByTestId('subtitle-source-102')).not.toHaveClass('is-interim');
    // Pending translation: a dim placeholder in the reserved translation slot.
    expect(screen.getByTestId('subtitle-text-102')).toHaveClass('is-waiting');
    expect(screen.getByTestId('subtitle-text-101')).toHaveClass('is-translated');
  });

  it('reserves the translation slot while pending and drops the reservation once translated', () => {
    const interim = sampleEntries[2]!;
    const { rerender } = render(<SubtitleOverlay entries={[interim]} options={baseOptions} />);

    const ghost = screen.getByTestId('subtitle-reserve-103');
    expect(ghost).toHaveAttribute('aria-hidden', 'true');
    expect(ghost).toHaveAttribute('data-ghost', 'Hold on, reloading my...');
    // The reservation mirrors the rendered source line, speaker name included.
    expect(ghost).toHaveAttribute('data-speaker', 'Ren');
    expect(ghost).toBeEmptyDOMElement();

    rerender(
      <SubtitleOverlay
        entries={[{ ...interim, stage: 'translated', translated_text: 'ちょっと待って、リロード中…' }]}
        options={baseOptions}
      />,
    );
    expect(screen.queryByTestId('subtitle-reserve-103')).not.toBeInTheDocument();

    // Without the source line there is nothing to reserve: the source is shown in place.
    rerender(
      <SubtitleOverlay entries={[interim]} options={{ ...baseOptions, show_source_text: false }} />,
    );
    expect(screen.queryByTestId('subtitle-reserve-103')).not.toBeInTheDocument();
  });

  it('replaces the source in place when show_source_text is false', () => {
    const pending = sampleEntries[1]!;
    const { rerender } = render(
      <SubtitleOverlay entries={[pending]} options={{ ...baseOptions, show_source_text: false }} />,
    );
    expect(screen.queryByTestId('subtitle-source-102')).not.toBeInTheDocument();
    expect(screen.getByTestId('subtitle-text-102')).toHaveTextContent(pending.src_text);
    expect(screen.getByTestId('subtitle-text-102')).toHaveClass('is-pending');
    expect(screen.getByTestId('subtitle-text-102')).toHaveTextContent('Mina');

    rerender(
      <SubtitleOverlay
        entries={[{ ...pending, stage: 'translated', translated_text: '了解、階段にスモーク。' }]}
        options={{ ...baseOptions, show_source_text: false }}
      />,
    );
    expect(screen.getByTestId('subtitle-text-102')).toHaveTextContent('了解、階段にスモーク。');
    expect(screen.getByTestId('subtitle-text-102')).not.toHaveTextContent(pending.src_text);
  });

  it('hides speaker names when show_speaker_name is false', () => {
    render(
      <SubtitleOverlay entries={sampleEntries} options={{ ...baseOptions, show_speaker_name: false }} />,
    );
    expect(screen.queryByTestId('speaker-name-101')).not.toBeInTheDocument();
    expect(screen.queryByText('Alex')).not.toBeInTheDocument();
  });

  it('renders translation_failed entries with the source text and a one-line 翻訳失敗 note', () => {
    const failedEntry: SubtitleEntry = {
      utterance_id: 104,
      speaker_key: { source: 'mumble', user_id: 55 },
      speaker_name: 'Sora',
      speaker_color: '',
      src_text: 'Pull back to the tower, they have numbers.',
      translated_text: null,
      stage: 'translation_failed',
      timestamp_ms: 1700000004000,
      failure_reason: 'translation provider error',
    };

    const { rerender } = render(<SubtitleOverlay entries={[failedEntry]} options={baseOptions} />);
    expect(screen.getByTestId('subtitle-entry-104')).toHaveAttribute(
      'data-stage',
      'translation_failed',
    );
    expect(screen.getByTestId('subtitle-source-104')).toHaveTextContent(failedEntry.src_text);
    const note = screen.getByTestId('subtitle-text-104');
    expect(note).toHaveTextContent('翻訳失敗: translation provider error');
    expect(note).toHaveClass('is-failed', 'is-single-line');

    rerender(
      <SubtitleOverlay
        entries={[{ ...failedEntry, failure_reason: undefined }]}
        options={baseOptions}
      />,
    );
    expect(screen.getByTestId('subtitle-text-104')).toHaveTextContent(/^翻訳失敗$/);
  });

  it('announces subtitle updates politely to screen readers', () => {
    render(<SubtitleOverlay entries={sampleEntries} options={baseOptions} />);
    expect(screen.getByTestId('subtitle-list')).toHaveAttribute('aria-live', 'polite');
  });

  it('sizes the fixed region by line count and applies typography settings as CSS variables', () => {
    render(
      <SubtitleOverlay
        entries={sampleEntries}
        options={{
          ...baseOptions,
          max_lines: 3,
          font_size_px: 24,
          line_height: 1.25,
          font_family: 'serif',
          font_weight: 800,
          outline_px: 3,
          background_opacity: 0,
        }}
      />,
    );
    const overlay = screen.getByTestId('subtitle-overlay');
    expect(overlay.style.getPropertyValue('--subtitle-max-lines')).toBe('3');
    expect(overlay.style.getPropertyValue('--subtitle-line-px')).toBe('30px');
    expect(overlay.style.getPropertyValue('--subtitle-font-size')).toBe('24px');
    expect(overlay.style.getPropertyValue('--subtitle-font-weight')).toBe('800');
    expect(overlay.style.getPropertyValue('--subtitle-font-family')).toBe(OVERLAY_FONT_STACKS.serif);
    expect(overlay.style.getPropertyValue('--subtitle-text-shadow')).toBe(outlineTextShadow(3));
    expect(overlay.style.getPropertyValue('--overlay-opacity')).toBe('0');
  });

  it('renders at most max_lines utterances and shows an empty state only in the preview', () => {
    const { rerender } = render(
      <SubtitleOverlay entries={sampleEntries} options={{ ...baseOptions, max_lines: 2 }} />,
    );
    expect(screen.queryByTestId('subtitle-entry-101')).not.toBeInTheDocument();
    expect(screen.getByTestId('subtitle-entry-102')).toBeInTheDocument();
    expect(screen.getByTestId('subtitle-entry-103')).toBeInTheDocument();

    rerender(<SubtitleOverlay entries={[]} options={baseOptions} />);
    expect(screen.getByTestId('overlay-empty-state')).toHaveTextContent(
      'Waiting for voice chat utterances…',
    );

    rerender(<SubtitleOverlay entries={[]} options={baseOptions} frameless={true} />);
    expect(screen.queryByTestId('overlay-empty-state')).not.toBeInTheDocument();
  });

  it('fades out after fade_out_seconds without new speech and shows new speech again', () => {
    vi.useFakeTimers();
    const first = [sampleEntries[0]!];
    const { rerender } = render(
      <SubtitleOverlay entries={first} options={baseOptions} frameless={true} />,
    );
    const overlay = screen.getByTestId('subtitle-overlay');

    act(() => {
      vi.advanceTimersByTime(7_900);
    });
    expect(overlay).not.toHaveClass('is-idle');

    act(() => {
      vi.advanceTimersByTime(200);
    });
    expect(overlay).toHaveClass('is-idle');
    expect(screen.getByTestId('subtitle-entry-101')).toBeInTheDocument();

    act(() => {
      vi.advanceTimersByTime(SUBTITLE_FADE_TRANSITION_MS);
    });
    expect(screen.queryByTestId('subtitle-entry-101')).not.toBeInTheDocument();

    // New speech: only the new utterance is shown, and the overlay is visible again.
    rerender(
      <SubtitleOverlay
        entries={[...first, sampleEntries[2]!]}
        options={baseOptions}
        frameless={true}
      />,
    );
    expect(overlay).not.toHaveClass('is-idle');
    expect(screen.queryByTestId('subtitle-entry-101')).not.toBeInTheDocument();
    expect(screen.getByTestId('subtitle-entry-103')).toBeInTheDocument();
  });

  it('keeps faded subtitles hidden when fade_out_seconds changes afterwards', () => {
    vi.useFakeTimers();
    const first = [sampleEntries[0]!];
    const { rerender } = render(
      <SubtitleOverlay entries={first} options={baseOptions} frameless={true} />,
    );
    act(() => {
      vi.advanceTimersByTime(8_000);
    });
    act(() => {
      vi.advanceTimersByTime(SUBTITLE_FADE_TRANSITION_MS);
    });
    expect(screen.queryByTestId('subtitle-entry-101')).not.toBeInTheDocument();

    // Disabling the fade does not bring the old subtitles back.
    rerender(
      <SubtitleOverlay
        entries={first}
        options={{ ...baseOptions, fade_out_seconds: 0 }}
        frameless={true}
      />,
    );
    expect(screen.queryByTestId('subtitle-entry-101')).not.toBeInTheDocument();
    expect(screen.getByTestId('subtitle-overlay')).toHaveClass('is-empty');
  });

  it('completes a started fade-out even if the duration is raised meanwhile', () => {
    vi.useFakeTimers();
    const first = [sampleEntries[0]!];
    const { rerender } = render(
      <SubtitleOverlay entries={first} options={baseOptions} frameless={true} />,
    );
    act(() => {
      vi.advanceTimersByTime(8_000);
    });
    expect(screen.getByTestId('subtitle-overlay')).toHaveClass('is-idle');

    rerender(
      <SubtitleOverlay
        entries={first}
        options={{ ...baseOptions, fade_out_seconds: 60 }}
        frameless={true}
      />,
    );
    act(() => {
      vi.advanceTimersByTime(SUBTITLE_FADE_TRANSITION_MS);
    });
    expect(screen.queryByTestId('subtitle-entry-101')).not.toBeInTheDocument();
  });

  it('applies a changed duration relative to the last speech before the fade starts', () => {
    vi.useFakeTimers();
    const first = [sampleEntries[0]!];
    const { rerender } = render(
      <SubtitleOverlay entries={first} options={baseOptions} frameless={true} />,
    );
    act(() => {
      vi.advanceTimersByTime(5_000);
    });
    // Raised to 20s: fades 20s after the speech, not 20s after the change.
    rerender(
      <SubtitleOverlay
        entries={first}
        options={{ ...baseOptions, fade_out_seconds: 20 }}
        frameless={true}
      />,
    );
    act(() => {
      vi.advanceTimersByTime(14_900);
    });
    expect(screen.getByTestId('subtitle-overlay')).not.toHaveClass('is-idle');
    act(() => {
      vi.advanceTimersByTime(200);
    });
    expect(screen.getByTestId('subtitle-overlay')).toHaveClass('is-idle');
  });

  it('marks an overlay without visible subtitles as empty (no background box)', () => {
    const { rerender } = render(<SubtitleOverlay entries={[]} options={baseOptions} frameless={true} />);
    expect(screen.getByTestId('subtitle-overlay')).toHaveClass('is-empty');
    rerender(<SubtitleOverlay entries={sampleEntries} options={baseOptions} frameless={true} />);
    expect(screen.getByTestId('subtitle-overlay')).not.toHaveClass('is-empty');
  });

  it('never fades when fade_out_seconds is 0, nor in the settings preview by default', () => {
    vi.useFakeTimers();
    const { rerender } = render(
      <SubtitleOverlay
        entries={sampleEntries}
        options={{ ...baseOptions, fade_out_seconds: 0 }}
        frameless={true}
      />,
    );
    act(() => {
      vi.advanceTimersByTime(600_000);
    });
    expect(screen.getByTestId('subtitle-overlay')).not.toHaveClass('is-idle');
    expect(screen.getByTestId('subtitle-entry-101')).toBeInTheDocument();

    rerender(<SubtitleOverlay entries={[...sampleEntries]} options={baseOptions} />);
    act(() => {
      vi.advanceTimersByTime(60_000);
    });
    expect(screen.getByTestId('subtitle-overlay')).not.toHaveClass('is-idle');
  });

  it('is click-through while locked and a drag region (no buttons) while unlocked', () => {
    const onStartDrag = vi.fn();
    const { rerender } = render(
      <SubtitleOverlay
        entries={sampleEntries}
        options={baseOptions}
        frameless={true}
        onStartDrag={onStartDrag}
      />,
    );
    const overlay = screen.getByTestId('subtitle-overlay');
    expect(overlay).toHaveClass('is-frameless', 'is-locked');
    expect(overlay).not.toHaveAttribute('data-tauri-drag-region');
    expect(screen.queryByTestId('overlay-unlock-hint')).not.toBeInTheDocument();
    fireEvent.mouseDown(overlay);
    expect(onStartDrag).not.toHaveBeenCalled();

    rerender(
      <SubtitleOverlay
        entries={sampleEntries}
        options={{ ...baseOptions, locked: false }}
        frameless={true}
        onStartDrag={onStartDrag}
      />,
    );
    expect(overlay).toHaveClass('is-unlocked');
    expect(overlay).toHaveAttribute('data-tauri-drag-region');
    expect(screen.getByTestId('overlay-unlock-hint')).toHaveTextContent('Ctrl+Alt+L');
    expect(within(overlay).queryAllByRole('button')).toHaveLength(0);
    fireEvent.mouseDown(screen.getByTestId('subtitle-text-101'));
    expect(onStartDrag).toHaveBeenCalledTimes(1);
  });
});

describe('outlineTextShadow', () => {
  it('draws an 8-direction outline of the requested width plus a soft shadow', () => {
    const shadow = outlineTextShadow(2);
    expect(shadow.split('),').length).toBe(9);
    expect(shadow).toContain('-2px -2px 0');
    expect(shadow).toContain('2px 2px 0');
  });

  it('falls back to a drop shadow only for width 0', () => {
    expect(outlineTextShadow(0)).toBe('0 1px 3px rgba(0, 0, 0, 0.9)');
  });
});

describe('SubtitleOverlay reservation without speaker names', () => {
  it('omits the speaker from the reservation when speaker names are hidden', () => {
    render(
      <SubtitleOverlay
        entries={[sampleEntries[2]!]}
        options={{ ...baseOptions, show_speaker_name: false }}
      />,
    );
    expect(screen.getByTestId('subtitle-reserve-103')).not.toHaveAttribute('data-speaker');
  });
});
