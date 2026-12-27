import { expect, test } from './fixtures.ts';
import { batchOf, pageHtml } from './site.ts';

test('navigating away sends the queued batch with $pageleave in one beacon', async ({
  page,
  context,
  site,
}) => {
  site.config.policy = { mode: 'full', version: 1 };
  const init = { autocapture: false, forms: false };
  site.page('/', pageHtml({ init, body: '<h1>First</h1><a href="/other">other</a>' }));
  site.page('/other', pageHtml({ init, body: '<h1>Other</h1>' }));
  await context.addCookies([
    { name: '_hx_id', value: '0190a3b4-5c6d-7e8f-9a0b-1c2d3e4f5a6b', url: site.origin() },
  ]);
  await page.goto(site.origin());
  // queue an event, then leave before the 2 s timer: only the unload path can deliver it
  await page.evaluate(() => {
    window.hx.track('before_leave', { n: 1 });
  });
  expect(site.receiver.requests).toHaveLength(0);
  await page.goto(`${site.origin()}/other`);

  await site.waitForMessage((m) => m.event === '$pageleave');
  const req = site.receiver.requests.find((r) => batchOf(r).some((m) => m.event === '$pageleave'));
  expect(req).toBeDefined();
  const events = batchOf(req as NonNullable<typeof req>).map((m) => m.event ?? m.type);
  expect(events).toEqual(['page', 'before_leave', '$pageleave']);
  expect(String(req?.headers['content-type'])).toContain('text/plain');
  const leave = batchOf(req as NonNullable<typeof req>).at(-1);
  const props = leave?.properties as { engaged_ms?: unknown; scroll_depth?: unknown };
  expect(typeof props.engaged_ms).toBe('number');
  expect(typeof props.scroll_depth).toBe('number');
  expect(leave?.context.page?.path).toBe('/');
});
