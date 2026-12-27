import type { Page } from '@playwright/test';
import { createRequire } from 'node:module';

const require = createRequire(import.meta.url);

interface AxeNode {
  target: unknown[];
  html: string;
}
interface AxeViolation {
  id: string;
  impact?: string | null;
  help: string;
  nodes: AxeNode[];
}
declare global {
  interface Window {
    axe: { run: (context?: unknown, options?: unknown) => Promise<{ violations: AxeViolation[] }> };
  }
}

/** How long a settle step waits for the page to come to rest. */
const SETTLE_LIMIT_MS = 5_000;

/** The most scans one call makes: the first, and two more when motion was seen during a scan. */
const MAX_SCANS = 3;

/** Base UI's enter and exit states; the opacity transition only starts once these are gone. */
const BASE_UI_STATES = '[data-starting-style], [data-ending-style]';

/**
 * Waits until the page is at rest, or `SETTLE_LIMIT_MS` passes: no finite CSS transition or
 * animation is running and no element is in a Base UI enter or exit state, held across two
 * animation frames. axe weighs contrast by opacity and reads colours as they are mid-transition,
 * so a toast fading in or a button changing variant fails color-contrast for a moment.
 *
 * Both checks are needed. A Base UI toast mounts with `data-starting-style` (opacity 0, no
 * animation yet) and the attribute goes a frame or two later, only then the transition starts, so
 * `document.getAnimations()` is empty in that first window. Infinite animations (a spinner) never
 * end and are not waited for.
 */
export async function settle(page: Page): Promise<void> {
  await page.evaluate(
    async ({ limit, states }) => {
      const deadline = Date.now() + limit;
      const frame = () =>
        new Promise<void>((resolve) => {
          requestAnimationFrame(() => {
            resolve();
          });
        });
      const finiteRunning = () =>
        document
          .getAnimations()
          .filter(
            (a) =>
              a.playState === 'running' &&
              Number.isFinite(Number(a.effect?.getComputedTiming().endTime ?? Infinity)),
          );
      const atRest = () => finiteRunning().length === 0 && !document.querySelector(states);
      while (Date.now() < deadline) {
        const running = finiteRunning();
        if (running.length > 0) {
          await Promise.race([
            Promise.allSettled(running.map((a) => a.finished)),
            new Promise((resolve) => setTimeout(resolve, deadline - Date.now())),
          ]);
          continue;
        }
        if (!atRest()) {
          await frame();
          continue;
        }
        // Base UI sets and removes its attributes across frames: the quiet must hold for two.
        await frame();
        await frame();
        if (atRest()) return;
      }
    },
    { limit: SETTLE_LIMIT_MS, states: BASE_UI_STATES },
  );
}

export interface ScanResult {
  violations: { id: string; impact?: string | null | undefined; help: string; nodes: AxeNode[] }[];
  /** True when a transition, a finite animation or a Base UI enter or exit state began mid-scan. */
  sawMotion: boolean;
}

/**
 * Runs axe once and reports whether motion started while it ran. The guard listens for
 * `transitionrun` and `animationstart` (infinite animations are ignored) and watches for Base UI's
 * state attributes appearing, on existing and on newly added elements. It keeps watching for two
 * animation frames after axe resolves, because animation events are dispatched in the rendering
 * steps, after the script that started the motion. Motion already under way when the guard starts
 * (settle and the scan are separate page calls) counts as seen. Exported for a11y-helper.spec.ts.
 */
export async function scanOnce(page: Page, states: string): Promise<ScanResult> {
  return page.evaluate(async (selector) => {
    let sawMotion = false;
    const attrs = ['data-starting-style', 'data-ending-style'];
    const onTransition = () => {
      sawMotion = true;
    };
    const onAnimation = (event: Event) => {
      const { target, animationName } = event as AnimationEvent;
      const animation =
        target instanceof Element
          ? target
              .getAnimations({ subtree: true })
              .find((a) => a instanceof CSSAnimation && a.animationName === animationName)
          : undefined;
      const end = animation?.effect?.getComputedTiming().endTime;
      // An animation that cannot be found has already ended: that is motion too.
      if (end === undefined || Number.isFinite(Number(end))) sawMotion = true;
    };
    const observer = new MutationObserver((records) => {
      for (const record of records) {
        if (record.type === 'attributes') {
          if (
            record.target instanceof Element &&
            attrs.some((a) => record.target instanceof Element && record.target.hasAttribute(a))
          )
            sawMotion = true;
        } else {
          for (const node of record.addedNodes) {
            if (
              node instanceof Element &&
              (node.matches(selector) || node.querySelector(selector))
            ) {
              sawMotion = true;
            }
          }
        }
      }
    });
    document.addEventListener('transitionrun', onTransition, true);
    document.addEventListener('animationstart', onAnimation, true);
    observer.observe(document, {
      subtree: true,
      childList: true,
      attributes: true,
      attributeFilter: attrs,
    });
    // Motion that began between `settle` and now (its events fired before the listeners existed).
    const alreadyMoving = document
      .getAnimations()
      .some(
        (a) =>
          a.playState === 'running' &&
          Number.isFinite(Number(a.effect?.getComputedTiming().endTime ?? Infinity)),
      );
    if (alreadyMoving || document.querySelector(selector)) sawMotion = true;
    try {
      const result = await window.axe.run(document, { resultTypes: ['violations'] });
      const frame = () =>
        new Promise<void>((resolve) => {
          requestAnimationFrame(() => {
            resolve();
          });
        });
      await frame();
      await frame();
      return {
        sawMotion,
        violations: result.violations.map((v) => ({
          id: v.id,
          impact: v.impact,
          help: v.help,
          nodes: v.nodes.map((n) => ({ target: n.target.map(String), html: n.html.slice(0, 200) })),
        })),
      };
    } finally {
      document.removeEventListener('transitionrun', onTransition, true);
      document.removeEventListener('animationstart', onAnimation, true);
      observer.disconnect();
    }
  }, states);
}

/**
 * Injects the pinned `axe-core` into the page and fails on `critical` or `serious` violations
 * (plan D20: the final page of each journey). Lesser impacts are left to the component tests.
 *
 * The scan must describe the page at rest. It first settles (see `settle`), then scans. A toast
 * is added in a mutation's `onSuccess`, after the PATCH returns, which can be after the settle
 * step or even while axe runs, and it fades in from opacity 0 (admin-threads.spec.ts:96, the title
 * "New threads now default to Codex"). So a guard watches for motion that starts during the scan.
 * If it saw some, that scan is discarded, the page settles again and is scanned again, up to
 * `MAX_SCANS` scans in all. This is not a blind retry: it re-scans only when it observed motion
 * during the scan. The verdict comes from the last scan.
 */
export async function expectNoSeriousA11yViolations(page: Page): Promise<void> {
  await page.addScriptTag({ path: require.resolve('axe-core/axe.min.js') });
  let scan: ScanResult;
  let scans = 0;
  do {
    await settle(page);
    scan = await scanOnce(page, BASE_UI_STATES);
    scans += 1;
  } while (scan.sawMotion && scans < MAX_SCANS);
  const serious = scan.violations.filter((v) => v.impact === 'critical' || v.impact === 'serious');
  if (serious.length > 0) {
    const text = serious
      .map(
        (v) =>
          `${v.id} (${String(v.impact)}): ${v.help}\n` +
          v.nodes.map((n) => `  ${n.target.join(' ')}  ${n.html}`).join('\n'),
      )
      .join('\n');
    const unrest = scan.sawMotion
      ? `\nThe page did not come to rest during the scan: motion began in all ${String(scans)} scans, so these may be mid-transition colours.`
      : '';
    throw new Error(`axe found critical or serious violations on ${page.url()}:\n${text}${unrest}`);
  }
}
