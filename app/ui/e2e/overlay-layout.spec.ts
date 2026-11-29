import { expect, test, type Page } from '@playwright/test';

/** Layout acceptance tests for the subtitle overlay (issue #32). */

async function openOverlayPreview(page: Page) {
  await page.goto('/');
  await page.getByTestId('mode-overlay-btn').click();
  await expect(page.getByTestId('subtitle-overlay')).toBeVisible();
}

/**
 * Waits for an utterance to reach `stage`, polling every animation frame: the demo keeps the
 * pending stage for only ~450 ms, which `expect(...).toHaveAttribute` polling can miss.
 */
async function waitForStage(page: Page, id: number, stage: string) {
  await page.waitForFunction(
    ([testId, expected]) =>
      (document.querySelector(`[data-testid="${testId}"]`) as HTMLElement | null)?.dataset
        .stage === expected,
    [`subtitle-entry-${id}`, stage] as const,
    { polling: 'raf', timeout: 5000 },
  );
}

/** Position of every rendered subtitle text block (source lines and translation slots). */
function textPositions(page: Page) {
  return page.evaluate(() =>
    [...document.querySelectorAll('[data-testid=subtitle-list] li > p')].map((el) => {
      const li = el.closest('li') as HTMLElement;
      const rect = el.getBoundingClientRect();
      return { key: `${li.dataset.testid}/${el.className}`, y: rect.y, height: rect.height };
    }),
  );
}

/** Line boxes actually painted inside the visible subtitle region. */
function renderedLineCount(page: Page) {
  return page.evaluate(() => {
    const region = document.querySelector('[data-testid=subtitle-region]') as HTMLElement;
    const bounds = region.getBoundingClientRect();
    const tops = new Set<number>();
    const walker = document.createTreeWalker(region, NodeFilter.SHOW_TEXT);
    for (let node = walker.nextNode(); node; node = walker.nextNode()) {
      const range = document.createRange();
      range.selectNodeContents(node);
      for (const rect of range.getClientRects()) {
        const middle = rect.y + rect.height / 2;
        if (rect.width > 0 && middle > bounds.top && middle < bounds.bottom) {
          tops.add(Math.round(rect.y));
        }
      }
    }
    return tops.size;
  });
}

/** Where the newest utterance's speaker and the end of its translation are, relative to the region. */
function newestVisibility(page: Page, id: number) {
  return page.evaluate((utteranceId) => {
    const region = document.querySelector('[data-testid=subtitle-region]') as HTMLElement;
    const bounds = region.getBoundingClientRect();
    const inside = (rect: DOMRect) => rect.top >= bounds.top - 0.5 && rect.bottom <= bounds.bottom + 0.5;
    const speaker = document
      .querySelector(`[data-testid="speaker-name-${utteranceId}"]`)!
      .getBoundingClientRect();
    const text = document.querySelector(`[data-testid="subtitle-text-${utteranceId}"]`)!;
    const range = document.createRange();
    range.selectNodeContents(text);
    const lines = [...range.getClientRects()].filter((rect) => rect.width > 0);
    const li = document.querySelector(`[data-testid="subtitle-entry-${utteranceId}"]`)!;
    return {
      speakerVisible: inside(speaker),
      textEndVisible: inside(lines[lines.length - 1]!),
      newestAtTop: Math.abs(li.getBoundingClientRect().top - bounds.top) <= 0.5,
      masked: region.classList.contains('is-overflowing'),
    };
  }, id);
}

/** Reserved slot height vs. the source height and the cap (region minus source, >= 1 line). */
function reservation(page: Page, id: number) {
  return page.evaluate((utteranceId) => {
    const region = document.querySelector('[data-testid=subtitle-region]') as HTMLElement;
    const linePx = parseFloat(getComputedStyle(region).lineHeight);
    const regionHeight = region.getBoundingClientRect().height;
    const source = document
      .querySelector(`[data-testid="subtitle-source-${utteranceId}"]`)!
      .getBoundingClientRect().height;
    const reserve = document
      .querySelector(`[data-testid="subtitle-reserve-${utteranceId}"]`)!
      .getBoundingClientRect().height;
    const cap = Math.max(1, Math.floor((regionHeight - source + 0.5) / linePx)) * linePx;
    return { linePx, source, reserve, cap };
  }, id);
}

function overlayMetrics(page: Page) {
  return page.evaluate(() => {
    const overlay = document.querySelector('[data-testid=subtitle-overlay]') as HTMLElement;
    const region = document.querySelector('[data-testid=subtitle-region]') as HTMLElement;
    return {
      overlayHeight: overlay.getBoundingClientRect().height,
      regionHeight: region.getBoundingClientRect().height,
      linePx: parseFloat(getComputedStyle(region).lineHeight),
      maxLines: Number(overlay.style.getPropertyValue('--subtitle-max-lines')),
    };
  });
}

for (const viewport of [
  { width: 1440, height: 900 },
  { width: 390, height: 844 },
]) {
  test(`already shown subtitle text does not move when its translation arrives (${viewport.width}px)`, async ({
    page,
  }) => {
    await page.setViewportSize(viewport);
    await openOverlayPreview(page);

    for (let i = 0; i < 4; i += 1) {
      const id = 104 + i;
      await page.getByTestId('simulate-utterance-btn').click();
      await waitForStage(page, id, 'final_pending_translation');
      const before = await textPositions(page);

      await waitForStage(page, id, 'translated');
      const after = await textPositions(page);

      expect(after.map((p) => p.key)).toEqual(before.map((p) => p.key));
      for (const [index, position] of after.entries()) {
        const previous = before[index]!;
        expect(Math.abs(position.y - previous.y), `${position.key} moved`).toBeLessThan(0.5);
        expect(
          Math.abs(position.height - previous.height),
          `${position.key} resized`,
        ).toBeLessThan(0.5);
      }
      expect((await newestVisibility(page, id)).textEndVisible).toBe(true);
    }
  });
}

test('with max_lines 1 the speaker is shown while pending and the translation once it arrives', async ({
  page,
}) => {
  await page.setViewportSize({ width: 1440, height: 900 });
  await page.goto('/');
  await page.getByTestId('mode-settings-btn').click();
  await page.getByTestId('overlay-max-lines').fill('1');
  await page.getByTestId('mode-overlay-btn').click();
  // show_source_text stays at its default (on): the source line takes the only line while pending.

  for (let i = 0; i < 2; i += 1) {
    const id = 104 + i;
    await page.getByTestId('simulate-utterance-btn').click();
    await waitForStage(page, id, 'final_pending_translation');
    await expect(page.getByTestId(`subtitle-source-${id}`)).toHaveCount(1);
    const pending = await newestVisibility(page, id);
    expect(pending.speakerVisible).toBe(true);
    expect(pending.newestAtTop).toBe(true);
    // The top-edge fade never dims the newest speaker line.
    expect(pending.masked).toBe(false);

    await waitForStage(page, id, 'translated');
    const translated = await newestVisibility(page, id);
    expect(translated.textEndVisible).toBe(true);
  }
});

test('a long translation in a 2-line region shows its end', async ({ page }) => {
  await page.setViewportSize({ width: 1440, height: 900 });
  await page.goto('/');
  await page.getByTestId('mode-settings-btn').click();
  await page.getByTestId('overlay-max-lines').fill('2');
  await page.getByTestId('provider-tab-mock').click();
  await page.getByLabel('Output Prefix').fill('長い訳文のテストです。'.repeat(9));
  await page.getByTestId('mode-overlay-btn').click();

  await page.getByTestId('simulate-utterance-btn').click();
  await waitForStage(page, 104, 'final_pending_translation');
  const pending = await newestVisibility(page, 104);
  expect(pending.speakerVisible).toBe(true);
  // Source (1 line) + reservation (1 line) fill the region exactly while older lines are cut
  // above it: the top-edge fade must not dim the newest speaker line.
  expect(pending.newestAtTop).toBe(true);
  expect(pending.masked).toBe(false);
  await waitForStage(page, 104, 'translated');
  expect((await newestVisibility(page, 104)).textEndVisible).toBe(true);
});

test('the pending reservation matches the rendered source line count, capped to the region', async ({
  page,
}) => {
  await page.setViewportSize({ width: 390, height: 844 });
  await page.goto('/');
  await page.getByTestId('mode-settings-btn').click();
  await page.getByTestId('overlay-font-size').fill('32');
  await page.getByTestId('overlay-max-lines').fill('3');
  await page.getByTestId('mode-overlay-btn').click();

  let capped = 0;
  for (let i = 0; i < 2; i += 1) {
    const id = 104 + i;
    await page.getByTestId('simulate-utterance-btn').click();
    await waitForStage(page, id, 'final_pending_translation');
    const r = await reservation(page, id);
    expect(r.reserve).toBeCloseTo(Math.min(r.source, r.cap), 0);
    if (r.source > r.cap + 0.5) capped += 1;
    await waitForStage(page, id, 'translated');
  }
  // Precondition: at least one source is taller than the cap, so the cap is really exercised.
  expect(capped).toBeGreaterThan(0);

  // Uncapped (10 lines): the reservation equals the source exactly, speaker name included.
  await page.getByTestId('mode-settings-btn').click();
  await page.getByTestId('overlay-max-lines').fill('10');
  await page.getByTestId('mode-overlay-btn').click();
  for (let i = 0; i < 2; i += 1) {
    const id = 106 + i;
    await page.getByTestId('simulate-utterance-btn').click();
    await waitForStage(page, id, 'final_pending_translation');
    const r = await reservation(page, id);
    expect(r.source).toBeGreaterThanOrEqual(r.linePx * 2 - 0.5);
    expect(r.reserve).toBeCloseTo(r.source, 0);
    await waitForStage(page, id, 'translated');
  }
});

test('only the fade-out is animated (new speech appears at once)', async ({ page }) => {
  await openOverlayPreview(page);
  const transitions = await page.evaluate(() => {
    const overlay = document.querySelector('[data-testid=subtitle-overlay]') as HTMLElement;
    const visible = getComputedStyle(overlay).transitionProperty;
    overlay.classList.add('is-idle');
    const idle = getComputedStyle(overlay).transitionProperty;
    overlay.classList.remove('is-idle');
    return { visible, idle };
  });
  expect(transitions.visible).not.toMatch(/opacity|all/);
  expect(transitions.idle).toMatch(/opacity/);
});

test('overlay height stays within the configured line count for any number or length of utterances', async ({
  page,
}) => {
  await page.setViewportSize({ width: 390, height: 844 });
  await page.goto('/');
  await page.getByTestId('mode-settings-btn').click();

  // Long translations: the mock translator prepends this prefix to every utterance.
  await page.getByTestId('provider-tab-mock').click();
  await page.getByLabel('Output Prefix').fill('とても長い翻訳結果のテキストです。'.repeat(6));
  await page.getByTestId('overlay-max-lines').fill('3');

  await page.getByTestId('mode-overlay-btn').click();
  const initial = await overlayMetrics(page);
  expect(initial.maxLines).toBe(3);
  expect(initial.regionHeight).toBeCloseTo(initial.linePx * 3, 0);

  for (let i = 0; i < 6; i += 1) {
    const id = 104 + i;
    await page.getByTestId('simulate-utterance-btn').click();
    await waitForStage(page, id, 'translated');

    const metrics = await overlayMetrics(page);
    expect(metrics.overlayHeight).toBeCloseTo(initial.overlayHeight, 0);
    expect(metrics.regionHeight).toBeCloseTo(initial.linePx * 3, 0);
    expect(await renderedLineCount(page)).toBeLessThanOrEqual(3);
  }

  // The newest utterance alone is taller than the region here: once translated, the end of the
  // translation is what stays visible (its start is clipped at the top instead).
  expect((await newestVisibility(page, 109)).textEndVisible).toBe(true);
});

/** Vertical position of the given elements, by test id. */
function tops(page: Page, testIds: string[]) {
  return page.evaluate(
    (ids) =>
      ids.map((id) => document.querySelector(`[data-testid="${id}"]`)!.getBoundingClientRect().y),
    testIds,
  );
}

test('a translation longer than the reserved space grows the newest utterance and pushes earlier lines up by exactly that growth', async ({
  page,
}) => {
  await page.setViewportSize({ width: 1440, height: 900 });
  await page.goto('/');
  await page.getByTestId('mode-settings-btn').click();
  // Short source ("One enemy is rotating through upper tunnel.", one line) with a long
  // translation, as in JA->EN: the reservation (one line) cannot hold it.
  await page.getByTestId('provider-tab-mock').click();
  await page.getByLabel('Output Prefix').fill('長い訳文のテストです。'.repeat(9));
  await page.getByTestId('mode-overlay-btn').click();

  await page.getByTestId('simulate-utterance-btn').click();
  await waitForStage(page, 104, 'final_pending_translation');
  const earlier = ['subtitle-source-102', 'subtitle-source-103'];
  const before = await tops(page, earlier);
  const targetBefore = (await page.getByTestId('subtitle-target-104').boundingBox())!.height;

  await waitForStage(page, 104, 'translated');
  const after = await tops(page, earlier);
  const targetAfter = (await page.getByTestId('subtitle-target-104').boundingBox())!.height;
  const growth = targetAfter - targetBefore;

  const { linePx } = await overlayMetrics(page);
  expect(growth).toBeGreaterThanOrEqual(linePx - 0.5);
  for (const [index, y] of after.entries()) {
    expect(before[index]! - y).toBeCloseTo(growth, 0);
  }
  // The newest speaker line is still fully inside the region.
  const regionBox = (await page.getByTestId('subtitle-region').boundingBox())!;
  const speaker = (await page.getByTestId('speaker-name-104').boundingBox())!;
  expect(speaker.y).toBeGreaterThanOrEqual(regionBox.y - 0.5);
});

test('a shorter translation leaves no blank reserved lines', async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 844 });
  await openOverlayPreview(page);
  for (let i = 0; i < 2; i += 1) {
    const id = 104 + i;
    await page.getByTestId('simulate-utterance-btn').click();
    await waitForStage(page, id, 'translated');
    // Translated: the reservation is gone and the slot is exactly the translation's height.
    await expect(page.getByTestId(`subtitle-reserve-${id}`)).toHaveCount(0);
    const slot = (await page.getByTestId(`subtitle-target-${id}`).boundingBox())!;
    const text = (await page.getByTestId(`subtitle-text-${id}`).boundingBox())!;
    expect(slot.height).toBeCloseTo(text.height, 0);
  }
});

test('the subtitle region keeps its full height with no or few lines', async ({ page }) => {
  // Empty overlay window: the region is still max_lines tall, but no background box is drawn.
  await page.goto('/?window=overlay');
  const empty = await overlayMetrics(page);
  expect(empty.regionHeight).toBeCloseTo(empty.linePx * empty.maxLines, 0);
  const emptyBox = await page.evaluate(() => {
    const overlay = document.querySelector('[data-testid=subtitle-overlay]') as HTMLElement;
    const style = getComputedStyle(overlay);
    return { background: style.backgroundColor, shadow: style.boxShadow, border: style.borderTopColor };
  });
  expect(emptyBox.background).toBe('rgba(0, 0, 0, 0)');
  expect(emptyBox.shadow).toBe('none');
  expect(emptyBox.border).toBe('rgba(0, 0, 0, 0)');

  // A few one-line utterances in a 10-line region: still 10 lines tall.
  await page.goto('/');
  await page.getByTestId('mode-settings-btn').click();
  await page.locator('#show-source-text-checkbox').uncheck();
  await page.getByTestId('overlay-max-lines').fill('10');
  await page.getByTestId('mode-overlay-btn').click();
  const few = await overlayMetrics(page);
  const listHeight = (await page.getByTestId('subtitle-list').boundingBox())!.height;
  expect(listHeight).toBeLessThan(few.linePx * 5);
  expect(few.regionHeight).toBeCloseTo(few.linePx * 10, 0);
});

test('the overlay window chrome matches the height Rust sizes the window to', async ({ page }) => {
  await page.goto('/?window=overlay');
  const chrome = await page.evaluate(() => {
    const shell = document.querySelector('[data-testid=pure-overlay-window]') as HTMLElement;
    const overlay = document.querySelector('[data-testid=subtitle-overlay]') as HTMLElement;
    const region = document.querySelector('[data-testid=subtitle-region]') as HTMLElement;
    const shellStyle = getComputedStyle(shell);
    return (
      parseFloat(shellStyle.paddingTop) +
      parseFloat(shellStyle.paddingBottom) +
      overlay.getBoundingClientRect().height -
      region.getBoundingClientRect().height
    );
  });
  // OVERLAY_WINDOW_CHROME_PX in app/src-tauri/src/state.rs
  expect(chrome).toBeCloseTo(62, 1);
});

test('the unlock hint does not cover any subtitle line', async ({ page }) => {
  await page.goto('/');
  await page.getByTestId('mode-settings-btn').click();
  await page.locator('#lock-overlay-checkbox').uncheck();
  await page.getByTestId('mode-overlay-btn').click();
  const hint = (await page.getByTestId('overlay-unlock-hint').boundingBox())!;
  const region = (await page.getByTestId('subtitle-region').boundingBox())!;
  expect(hint.y + hint.height).toBeLessThanOrEqual(region.y);
});

test('subtitle region is announced politely and the overlay has no buttons', async ({ page }) => {
  await openOverlayPreview(page);
  await expect(page.getByTestId('subtitle-list')).toHaveAttribute('aria-live', 'polite');
  await expect(page.getByTestId('subtitle-overlay').getByRole('button')).toHaveCount(0);
});
