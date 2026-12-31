import { expect, type Page } from '@playwright/test';

/**
 * Waits until the page has loaded what it shows. A late answer often has no mark on the screen: a
 * chip shows only its key until its title arrives, and a part that arrives above moves what is
 * below it. So this asks the page itself (the mock build counts, `src/mocks/reads.ts`) whether a
 * request or a read is still open, and looks for the marks of parts that are loading. Then it does
 * so again once everything has been drawn, because what an answer draws can start the next read.
 *
 * It cannot see a part whose code is still loading and that shows nothing meanwhile: wait for that
 * by what it brings, as `live-dot.ts` does.
 */
export async function loaded(page: Page): Promise<void> {
  await expect
    .poll(() => page.evaluate(stillLoading), {
      message: 'what the page still loads',
      intervals: [50],
    })
    .toBe(0);
}

/** Runs in the page: how much is loading now or, when nothing is, after the next drawing. */
async function stillLoading(): Promise<number> {
  const { wraptMockReads } = window as unknown as {
    wraptMockReads: () => { waiting: number; ended: number };
  };
  // A "Loading …" line, a person without a name yet, and a text whose renderer is still loading
  // (`MarkdownText` holds its place with an invisible copy).
  const marks = () =>
    document.querySelectorAll('[data-person-avatar="loading"], [aria-hidden="true"][data-text]')
      .length +
    [...document.querySelectorAll('[role="status"]')].filter((status) =>
      /^\s*Loading/.test(status.getAttribute('aria-label') ?? status.textContent),
    ).length;
  const before = wraptMockReads();
  const loading = before.waiting + marks();
  if (loading > 0) return loading;
  // Two frames, and after each everything the page had queued: a background task runs last.
  for (let i = 0; i < 2; i++) {
    await new Promise((resolve) => requestAnimationFrame(resolve));
    await scheduler.postTask(() => undefined, { priority: 'background' });
  }
  const after = wraptMockReads();
  return after.waiting + after.ended - before.ended + marks();
}
