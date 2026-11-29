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
    }
  });
}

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

  // The newest translation ends at the bottom of the region (bottom-up stacking).
  const regionBox = await page.getByTestId('subtitle-region').boundingBox();
  const newest = await page.getByTestId('subtitle-text-109').boundingBox();
  expect(newest!.y + newest!.height).toBeLessThanOrEqual(regionBox!.y + regionBox!.height + 0.5);
});

test('subtitle region is announced politely and the overlay has no buttons', async ({ page }) => {
  await openOverlayPreview(page);
  await expect(page.getByTestId('subtitle-list')).toHaveAttribute('aria-live', 'polite');
  await expect(page.getByTestId('subtitle-overlay').getByRole('button')).toHaveCount(0);
});
