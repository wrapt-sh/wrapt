import { pageHtml } from './site.ts';
import { expect, flush, test } from './fixtures.ts';

const ID = '0190a3b4-5c6d-7e8f-9a0b-1c2d3e4f5a6b';

test('SPA routes send pageviews: pushState, replaceState, popstate, 1 s dedupe', async ({
  page,
  context,
  site,
}) => {
  site.config.policy = { mode: 'full', version: 1 };
  site.page('/', pageHtml({ init: { autocapture: false, forms: false } }));
  await context.addCookies([{ name: '_hx_id', value: ID, url: site.origin() }]);
  await page.goto(site.origin());
  await flush(page);
  await site.waitForMessage((m) => m.type === 'page');

  await page.evaluate(() => {
    history.pushState({}, '', '/pricing');
    history.pushState({}, '', '/pricing'); // same URL within 1 s: suppressed
    history.replaceState({}, '', '/docs'); // a different URL: a new page
  });
  await flush(page);
  await site.waitForCount(3, (m) => m.type === 'page');

  await page.evaluate(() => {
    history.back();
  });
  await flush(page);
  await site.waitForCount(4, (m) => m.type === 'page');

  const pages = site.messages().filter((m) => m.type === 'page');
  expect(pages.map((m) => (m.properties as { path: string }).path)).toEqual([
    '/',
    '/pricing',
    '/docs',
    '/pricing', // back: the duplicate pushState left two /pricing entries, the second was replaced
  ]);
  for (const m of pages) expect(m.anonymousId).toBe(ID);
  // the page a route leaves gets a $pageleave with engagement data
  const leaves = site.messages().filter((m) => m.event === '$pageleave');
  expect(leaves.length).toBeGreaterThanOrEqual(2);
  expect(leaves[0]?.context.page?.path).toBe('/');
  const props = leaves[0]?.properties as { engaged_ms?: unknown; scroll_depth?: unknown };
  expect(typeof props.engaged_ms).toBe('number');
  expect(typeof props.scroll_depth).toBe('number');
  // context.page follows the route
  expect(pages[1]?.context.page).toMatchObject({ path: '/pricing' });
});
