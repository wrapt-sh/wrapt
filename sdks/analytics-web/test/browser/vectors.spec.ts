/** Review m1: every `web` vector of the shared suite, played through the built tracker. */
import { loadWebVectors, matchMessages } from '@wrapt/analytics-conformance';
import { expect, test } from './fixtures.ts';
import { pageHtml } from './site.ts';

const vectors = loadWebVectors().filter((v) => v.targets.includes('web'));

test('there are web vectors to play', () => {
  expect(vectors.length).toBeGreaterThan(0);
});

for (const v of vectors) {
  test(`vector ${v.name}`, async ({ page, context, site }) => {
    // vectors describe a human visitor: hide Playwright's navigator.webdriver
    await page.addInitScript(() => {
      Object.defineProperty(navigator, 'webdriver', { get: () => false });
    });
    if (v.page?.gpc) {
      await page.addInitScript(() => {
        Object.defineProperty(navigator, 'globalPrivacyControl', { value: true });
      });
    }
    site.config.policy = v.policy;
    const url = new URL(v.page?.url ?? '/', site.origin());
    site.page(url.pathname, pageHtml({ init: { ...v.config } }));
    const cookies = Object.entries(v.page?.cookies ?? {}).map(([name, value]) => ({
      name,
      value,
      url: site.origin(),
    }));
    if (cookies.length > 0) await context.addCookies(cookies);

    await page.goto(url.toString());
    await page.evaluate(async (calls) => {
      const hx = window.hx as unknown as Record<string, (...a: unknown[]) => unknown>;
      for (const c of calls) await hx[c.method]?.(...c.args);
    }, v.calls);
    await page.evaluate(() => window.hx.flush());

    const mode = v.expect.match ?? 'exact';
    const want = v.expect.messages.length;
    // deterministic wait: until the receiver holds enough messages, then compare once more
    await site.receiver
      .waitFor(() => site.messages().length >= want, 10_000)
      .catch(() => undefined);
    await page.evaluate(() => window.hx.flush());
    const r = matchMessages(site.messages(), v.expect.messages, mode);
    expect(r.ok ? 'ok' : r.message, JSON.stringify(site.messages(), null, 1)).toBe('ok');
  });
}
