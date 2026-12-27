/**
 * ITP-like expiry: the edge issues `_hx_id` with a very short Max-Age (as Safari's cap would). After
 * it expires the next event goes without an `anonymousId`, the edge issues a new cookie, and the
 * tracker never wrote the cookie itself. This simulates expiry; it does not reproduce Safari's ITP.
 */
import { expect, flush, test } from './fixtures.ts';
import { pageHtml } from './site.ts';

declare global {
  interface Window {
    __cookieWrites: string[];
  }
}

test('after _hx_id expires the next event has no anonymousId and the edge issues a new cookie', async ({
  page,
  site,
}) => {
  site.config.policy = { mode: 'full', version: 1 };
  site.config.maxAge = 1;
  site.page('/', pageHtml({ init: { autocapture: false, forms: false } }));
  // spy on every write to document.cookie, before any page script runs
  await page.addInitScript(() => {
    window.__cookieWrites = [];
    const desc = Object.getOwnPropertyDescriptor(Document.prototype, 'cookie');
    const getter = desc?.get?.bind(document);
    const setter = desc?.set?.bind(document);
    if (!getter || !setter) return;
    Object.defineProperty(document, 'cookie', {
      configurable: true,
      get() {
        return getter() as string;
      },
      set(v: string) {
        window.__cookieWrites.push(v);
        setter(v);
      },
    });
  });

  await page.goto(site.origin());
  await flush(page);
  const first = await site.waitForMessage((m) => m.type === 'page');
  expect(first.anonymousId).toBeUndefined(); // bootstrap: the edge has not issued an ID yet
  await site.receiver.waitFor(() => site.issued.length === 1);
  const issuedId = site.issued[0]?.id as string;

  // an event built while the cookie is still alive carries it
  const during = await page.evaluate(async () => {
    const live = /(?:^|;\s*)_hx_id=([^;]+)/.exec(document.cookie)?.[1] ?? null;
    window.hx.track('during');
    await window.hx.flush();
    return live;
  });
  if (during !== null) {
    expect(during).toBe(issuedId);
    const m = await site.waitForMessage((x) => x.event === 'during');
    expect(m.anonymousId).toBe(issuedId);
  }

  // wait for the expiry (the browser drops the cookie)
  await page.waitForFunction(() => !/(?:^|;\s*)_hx_id=/.test(document.cookie));
  await page.evaluate(async () => {
    window.hx.track('after_expiry');
    await window.hx.flush();
  });
  const after = await site.waitForMessage((m) => m.event === 'after_expiry');
  expect(after.anonymousId).toBeUndefined();
  await site.receiver.waitFor(() => site.issued.length === 2);
  expect(site.issued[1]?.id).not.toBe(issuedId);

  await flush(page);
  const writes = await page.evaluate(() => window.__cookieWrites);
  expect(writes.some((w) => w.startsWith('_hx_id='))).toBe(false);
  expect(writes.some((w) => w.startsWith('_hx_sid='))).toBe(false);
});
