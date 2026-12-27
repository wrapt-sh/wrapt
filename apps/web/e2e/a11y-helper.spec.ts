import { expect, test } from '@playwright/test';
import { createRequire } from 'node:module';
import { expectNoSeriousA11yViolations, scanOnce, settle } from './support/a11y.ts';

const require = createRequire(import.meta.url);

/*
 * The axe helper scans the page at rest, not halfway through a CSS transition. axe weighs a
 * text's contrast by its opacity, so a toast fading in (admin-threads.spec.ts:96,
 * the title "New threads now default to Codex") or a button changing colours failed the
 * journeys as color-contrast (serious) now and then. These pages need no server.
 */

const PAGE = `<!doctype html>
<html lang="en">
  <head><title>Transition fixture</title></head>
  <body style="background:#fff"><!-- color-check-ignore: a contrast fixture needs literal colours -->
    <main>
      <h1>Transition fixture</h1>
      <p id="fading" style="color:#111; opacity: 0.15; transition: opacity 1500ms linear">Saved, fictional.example</p><!-- color-check-ignore: a contrast fixture needs literal colours -->
    </main>
  </body>
</html>`;

test('the axe helper waits for a running transition to end before it scans', async ({ page }) => {
  await page.setContent(PAGE);
  // Start a fade from 0.15 to 1; until it is well on its way, the text fails contrast.
  await page.evaluate(() => {
    const fading = document.getElementById('fading');
    if (!fading) throw new Error('no fixture');
    fading.getBoundingClientRect();
    fading.style.opacity = '1';
  });
  expect(await page.evaluate(() => document.getAnimations().length)).toBe(1);
  await expectNoSeriousA11yViolations(page);
  expect(await page.evaluate(() => document.getAnimations().length)).toBe(0);
});

/*
 * A toast added after the helper has settled, while axe runs (the real race: the toast is added
 * in a mutation's onSuccess, after the PATCH returns). The fixture hooks `window.axe` so that the
 * first `run` call first inserts a toast that starts at opacity 0.15 and fades in.
 */
const SCAN_RACE_PAGE = `<!doctype html>
<html lang="en">
  <head><title>Scan race fixture</title></head>
  <body style="background:#fff"><!-- color-check-ignore: a contrast fixture needs literal colours -->
    <main><h1>Scan race fixture</h1></main>
    <script>
      let real;
      let wrapped = false;
      const hook = () => {
        if (wrapped || !real || typeof real.run !== 'function') return;
        wrapped = true;
        const run = real.run.bind(real);
        real.run = (...args) => {
          const toast = document.createElement('div');
          toast.id = 'toast';
          toast.textContent = 'Saved, fictional.example';
          toast.style.cssText = 'color:#111; opacity: 0.15; transition: opacity 2000ms linear'; // color-check-ignore: a contrast fixture needs literal colours
          document.body.append(toast);
          toast.getBoundingClientRect();
          toast.style.opacity = '1';
          real.run = run;
          return run(...args);
        };
      };
      Object.defineProperty(window, 'axe', {
        configurable: true,
        get() {
          hook();
          return real;
        },
        set(value) {
          real = value;
        },
      });
    </script>
  </body>
</html>`;

test('the axe helper scans again when a toast starts fading in during the scan', async ({
  page,
}) => {
  await page.setContent(SCAN_RACE_PAGE);
  await expectNoSeriousA11yViolations(page);
  expect(await page.evaluate(() => document.getAnimations().length)).toBe(0);
  expect(
    await page.evaluate(
      () => getComputedStyle(document.getElementById('toast') as Element).opacity,
    ),
  ).toBe('1');
});

/*
 * Base UI marks an entering element `data-starting-style` and a leaving one `data-ending-style`.
 * Neither has a running animation yet, so getAnimations() is empty; the helper must wait for the
 * attributes to go. A timer in the fixture ends the state 1500 ms after the page loads.
 */
function statePage(kind: 'starting' | 'ending'): string {
  const done =
    kind === 'starting'
      ? "el.removeAttribute('data-starting-style'); el.style.opacity = '1';"
      : 'el.remove();';
  return `<!doctype html>
<html lang="en">
  <head><title>Base UI state fixture</title></head>
  <body style="background:#fff"><!-- color-check-ignore: a contrast fixture needs literal colours -->
    <main>
      <h1>Base UI state fixture</h1>
      <div id="state" data-${kind}-style style="color:#111; opacity: 0.15">Saved, fictional.example</div><!-- color-check-ignore: a contrast fixture needs literal colours -->
    </main>
    <script>
      setTimeout(() => {
        const el = document.getElementById('state');
        ${done}
      }, 1500);
    </script>
  </body>
</html>`;
}

for (const kind of ['starting', 'ending'] as const) {
  test(`the axe helper waits for data-${kind}-style to go before it scans`, async ({ page }) => {
    await page.setContent(statePage(kind));
    expect(await page.evaluate(() => document.getAnimations().length)).toBe(0);
    await expectNoSeriousA11yViolations(page);
    expect(
      await page.evaluate(
        () => document.querySelectorAll('[data-starting-style],[data-ending-style]').length,
      ),
    ).toBe(0);
  });
}

test('the scan guard sees motion that began between settle and the scan', async ({ page }) => {
  await page.setContent(PAGE);
  await page.addScriptTag({ path: require.resolve('axe-core/axe.min.js') });
  await settle(page);
  // The fade starts after settle returned and its transitionrun is dispatched before the scan.
  await page.evaluate(async () => {
    const fading = document.getElementById('fading');
    if (!fading) throw new Error('no fixture');
    fading.style.transition = 'opacity 2000ms linear';
    fading.getBoundingClientRect();
    fading.style.opacity = '1';
    for (let i = 0; i < 2; i += 1) {
      await new Promise((resolve) => requestAnimationFrame(resolve));
    }
  });
  const scan = await scanOnce(page, '[data-starting-style], [data-ending-style]');
  expect(scan.sawMotion).toBe(true);
});
