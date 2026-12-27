import {
  CLIENT_KEY,
  idIn,
  killSwitch,
  payload,
  queueTrack,
  shell,
  type ShellOptions,
} from './site.ts';
import type { Visitor } from '@wrapt/flags-node';
import { country, documentHeaders, expect, setCookies, settleBriefly, test } from './fixtures.ts';

// ADR-0071 section 7 end to end: a server render with @wrapt/flags-node's visitor helper (and its
// unmodified bootstrapScript), the browser module loaded as x.js by the tracker, the fake CDN and
// the fake receiver. The page sets only `self.__hxf` extras *before* the generated script, which
// merges into them (plan D9).

/** The server template: evaluate first, then emit the bootstrap (it carries what was assigned). */
function serverPage(v: Visitor, o: ShellOptions = {}): string {
  const variant = v.evaluator.getVariant('AB-1') ?? 'A';
  return shell({
    bootstrap: v.bootstrapScript(),
    head: queueTrack('AB-1'),
    body: `<h1 id="variant">${variant}</h1>`,
    ...o,
  });
}

test('(a) a server-assigned page view logs exactly one exposure with the server variant and source server', async ({
  page,
  context,
  sites,
}) => {
  const site = await sites.start();
  const id = idIn('B');
  await setCookies(context, site, { _hx_id: id });
  site.page('/', (v) => {
    const variant = v.evaluator.getVariant('AB-1') ?? 'A';
    return shell({
      bootstrap: v.bootstrapScript(),
      head: queueTrack('AB-1'),
      body: `<h1 id="variant">${variant}</h1>`,
    });
  });
  await country(page, 'US');
  await page.goto(site.origin());
  await expect(page.locator('#variant')).toHaveText('B');
  const m = await site.waitForMessage((x) => x.event === 'experiment_exposure');
  await page.evaluate(() => window.hx.flush());
  await settleBriefly(page);
  expect(site.exposures()).toHaveLength(1);
  expect(m.properties).toMatchObject({
    experiment_key: 'AB-1',
    experiment_id: '018f2b6c-1111-7000-8000-000000000001',
    phase: 2,
    variation_key: 'B',
    variation_index: 1,
    unit_type: 'visitor',
    unit_id: id,
    flag_key: 'new-checkout',
    hash_version: 2,
    sdk: 'flags-web',
    source: 'server',
  });
  expect(m.properties).not.toHaveProperty('handoff_mismatch');
  expect(m.anonymousId).toBe(id);
  // the render itself logged nothing on the server side
  expect(site.serverReceiver.requests).toHaveLength(0);
});

test('(a2) a first visit gets the id from the server response, and the browser logs with it', async ({
  page,
  sites,
}) => {
  const site = await sites.start();
  site.page('/', (v) => serverPage(v));
  await country(page, 'US');
  await page.goto(site.origin());
  const m = await site.waitForMessage((x) => x.event === 'experiment_exposure');
  const set = site.pageCookies[0]?.find((c) => c.startsWith('_hx_id=')) ?? '';
  const id = /^_hx_id=([^;]+)/.exec(set)?.[1];
  expect(id).toBeDefined();
  expect(m.properties).toMatchObject({ unit_id: id, source: 'server' });
  expect(m.properties?.variation_key).toBe(await page.locator('#variant').textContent());
});

test('(b) the same request with JavaScript disabled logs nothing', async ({ browser, sites }) => {
  const site = await sites.start();
  const id = idIn('B');
  site.page('/', (v) => serverPage(v));
  const context = await browser.newContext({
    javaScriptEnabled: false,
    extraHTTPHeaders: { 'CloudFront-Viewer-Country': 'US' },
  });
  await setCookies(context, site, { _hx_id: id });
  const page = await context.newPage();
  await page.goto(site.origin());
  await expect(page.locator('#variant')).toHaveText('B');
  await settleBriefly(page);
  expect(site.receiver.requests).toHaveLength(0);
  expect(site.exposures()).toHaveLength(0);
  expect(site.serverReceiver.requests).toHaveLength(0);
  await context.close();
});

test('(c) consent-required country without a=1: no _hx_id cookie, zero exposures', async ({
  page,
  context,
  sites,
}) => {
  const site = await sites.start();
  // a stale id in the browser must be ignored too
  await setCookies(context, site, { _hx_id: idIn('B') });
  site.page('/', (v) => serverPage(v, { policy: { mode: 'consent_required', version: 1 } }));
  await country(page, 'DE');
  await page.goto(site.origin());
  await expect(page.locator('#variant')).toHaveText('A');
  expect(site.pageCookies[0]?.some((c) => c.startsWith('_hx_id='))).toBe(false);
  await page.evaluate(() => window.hx.flags.ready());
  await settleBriefly(page);
  expect(site.exposures()).toHaveLength(0);
  expect(site.serverReceiver.requests).toHaveLength(0);
});

test('(c2) review M2: consent granted while the payload loads does not turn an unenrolled server render into an exposure', async ({
  page,
  context,
  sites,
}) => {
  const site = await sites.start();
  await setCookies(context, site, { _hx_id: idIn('B') });
  site.page('/', (v) => serverPage(v, { policy: { mode: 'consent_required', version: 1 } }));
  await country(page, 'DE');
  // hold the browser's payload fetch (the fake CDN is cross-origin) until consent is granted
  let release: () => void = () => undefined;
  const gate = new Promise<void>((r) => {
    release = r;
  });
  let reached: () => void = () => undefined;
  const requested = new Promise<void>((r) => {
    reached = r;
  });
  await page.route(`${site.cdn.url}/flags/v1/**`, async (route) => {
    reached();
    await gate;
    await route.continue();
  });
  await page.goto(site.origin(), { waitUntil: 'commit' });
  await expect(page.locator('#variant')).toHaveText('A');
  await requested;
  await page.evaluate(() => {
    window.hx.consent({ analytics: true });
  });
  release();
  await page.evaluate(() => window.hx.flags.ready());
  await page.evaluate(() => window.hx.flush());
  await settleBriefly(page);
  expect(site.exposures()).toHaveLength(0);
  // a client-side evaluation by page code is still its own, normal exposure
  expect(await page.evaluate(() => window.hx.flags.getVariant('AB-1'))).toBe('B');
  await site.waitForMessage((x) => x.event === 'experiment_exposure');
});

test('(d) ?hx_force renders the forced variant and logs nothing; so does a header-only X-Hx-Force on a non-prod site', async ({
  page,
  context,
  sites,
}) => {
  const site = await sites.start();
  const id = idIn('A');
  await setCookies(context, site, { _hx_id: id });
  site.page('/', (v) => serverPage(v));
  await country(page, 'US');
  await page.goto(`${site.origin()}/?hx_force=AB-1:B`);
  await expect(page.locator('#variant')).toHaveText('B');
  await page.evaluate(() => window.hx.flags.ready());
  expect(await page.evaluate(() => window.hx.flags.getVariant('AB-1'))).toBe('B');
  await page.evaluate(() => window.hx.flush());
  await settleBriefly(page);
  expect(site.exposures()).toHaveLength(0);
  expect((await context.cookies()).some((c) => c.name === '_hx_force')).toBe(true);

  // the cookie carries the override to the next page view; clearing it ends it
  await page.goto(site.origin());
  await expect(page.locator('#variant')).toHaveText('B');
  await settleBriefly(page, 400);
  expect(site.exposures()).toHaveLength(0);
  await page.goto(`${site.origin()}/?hx_force=`);
  await expect(page.locator('#variant')).toHaveText('A');
  await expect.poll(() => site.exposures().length).toBe(1);
});

test('(d2) a header-only X-Hx-Force render logs nothing in the browser either (M2)', async ({
  page,
  context,
  sites,
}) => {
  const site = await sites.start({ environment: 'staging' });
  await setCookies(context, site, { _hx_id: idIn('A') });
  site.page('/', (v) => serverPage(v));
  await documentHeaders(page, { 'X-Hx-Force': 'AB-1:B', 'CloudFront-Viewer-Country': 'US' });
  await page.goto(site.origin());
  await expect(page.locator('#variant')).toHaveText('B');
  await page.evaluate(() => window.hx.flags.ready());
  expect(await page.evaluate(() => window.hx.flags.getVariant('AB-1'))).toBe('B');
  await page.evaluate(() => window.hx.flush());
  await settleBriefly(page);
  expect(site.exposures()).toHaveLength(0);
});

test('(d3) on a prod site the X-Hx-Force header is ignored, so the real assignment is logged', async ({
  page,
  context,
  sites,
}) => {
  const site = await sites.start({ environment: 'prod' });
  await setCookies(context, site, { _hx_id: idIn('A') });
  site.page('/', (v) => serverPage(v));
  await documentHeaders(page, { 'X-Hx-Force': 'AB-1:B', 'CloudFront-Viewer-Country': 'US' });
  await page.goto(site.origin());
  await expect(page.locator('#variant')).toHaveText('A');
  const m = await site.waitForMessage((x) => x.event === 'experiment_exposure');
  expect(m.properties).toMatchObject({ variation_key: 'A', source: 'server' });
});

test('(e) the server render had no payload but the browser fetch would succeed: zero exposures (M1)', async ({
  page,
  context,
  sites,
}) => {
  const site = await sites.start({ failServerFetch: true });
  await setCookies(context, site, { _hx_id: idIn('B') });
  site.page('/', (v) => serverPage(v));
  await country(page, 'US');
  await page.goto(site.origin());
  await expect(page.locator('#variant')).toHaveText('A'); // the server served defaults
  expect(site.flags.stats().fetchErrors).toBe(1);
  await page.evaluate(() => window.hx.flags.ready());
  expect(await page.evaluate(() => window.hx.flags.getVariant('AB-1'))).toBeUndefined();
  expect(await page.evaluate(() => window.hx.flags.isOn('new-checkout'))).toBe(false);
  await page.evaluate(() => {
    window.hx.flags.track('AB-1');
  });
  expect(await page.evaluate(() => window.hx.flags.stats().unassignedRender)).toBe(true);
  await page.evaluate(() => window.hx.flush());
  await settleBriefly(page);
  expect(site.exposures()).toHaveLength(0);
  // the CDN was never asked by the browser for this page view
  expect(site.cdn.requests.filter((r) => r.path.includes(CLIENT_KEY)).length).toBe(1);
});

test('(f) a kill switch published while the page is open changes the next isOn within one refresh (B1)', async ({
  page,
  context,
  sites,
}) => {
  const site = await sites.start();
  await setCookies(context, site, { _hx_id: idIn('B') });
  site.page('/', (v) => serverPage(v, { pre: 'self.__hxf={poll_interval_ms:300};' }));
  await country(page, 'US');
  await page.goto(site.origin());
  await page.evaluate(() => window.hx.flags.ready());
  expect(await page.evaluate(() => window.hx.flags.isOn('new-checkout'))).toBe(true);
  await site.waitForMessage((x) => x.event === 'experiment_exposure');

  site.cdn.setPayload(CLIENT_KEY, killSwitch('18'));
  await expect
    .poll(() => page.evaluate(() => window.hx.flags.isOn('new-checkout')), { timeout: 10_000 })
    .toBe(false);
  // the exposure already sent stays the only one
  await page.evaluate(() => window.hx.flush());
  expect(site.exposures()).toHaveLength(1);
  // the browser revalidated the latest object with the cache header
  expect(site.cdn.requests.some((r) => r.path === `/flags/v1/${CLIENT_KEY}.json`)).toBe(true);
});

test('client-side fallback: the variant is shown without flicker and exactly one exposure is logged', async ({
  page,
  context,
  sites,
}) => {
  const site = await sites.start();
  const id = idIn('B');
  await setCookies(context, site, { _hx_id: id });
  site.staticPage(
    '/',
    shell({
      loader: 'sx',
      pre: `self.__hxf=${JSON.stringify({ client_key: CLIENT_KEY, flags_host: site.cdn.flagsHost, poll_interval_ms: 0 })};`,
      body: `<div id="a" data-hx-exp="AB-1" data-hx-variant="A">control</div>
             <div id="b" data-hx-exp="AB-1" data-hx-variant="B">treatment</div>`,
    }),
  );
  await page.goto(site.origin());
  await expect(page.locator('#b')).toBeVisible();
  await expect(page.locator('#a')).toBeHidden();
  await expect(page.locator('html')).not.toHaveClass(/hx-flags-guard/);
  const m = await site.waitForMessage((x) => x.event === 'experiment_exposure');
  expect(m.properties).toMatchObject({ variation_key: 'B', source: 'browser', unit_id: id });
  await page.evaluate(() => window.hx.flush());
  await settleBriefly(page);
  expect(site.exposures()).toHaveLength(1);
});

test('client-side fallback: while the payload is on its way nothing is shown, then the variant', async ({
  page,
  context,
  sites,
}) => {
  const site = await sites.start({ publish: false });
  await setCookies(context, site, { _hx_id: idIn('B') });
  site.cdn.script(`/flags/v1/${CLIENT_KEY}.json`, [{ status: 200, body: payload(), delayMs: 150 }]);
  site.staticPage(
    '/',
    shell({
      loader: 'sx',
      pre: `self.__hxf=${JSON.stringify({ client_key: CLIENT_KEY, flags_host: site.cdn.flagsHost, poll_interval_ms: 0 })};`,
      body: `<div id="a" data-hx-exp="AB-1" data-hx-variant="A">control</div>
             <div id="b" data-hx-exp="AB-1" data-hx-variant="B">treatment</div>`,
    }),
  );
  await page.goto(site.origin(), { waitUntil: 'commit' });
  await page.waitForFunction(() => document.getElementById('a') !== null);
  // before the payload arrives both variants are hidden by the guard
  const early = await page.evaluate(() => ({
    a: getComputedStyle(document.getElementById('a') as HTMLElement).display,
    b: getComputedStyle(document.getElementById('b') as HTMLElement).display,
  }));
  expect(early).toEqual({ a: 'none', b: 'none' });
  await expect(page.locator('#b')).toBeVisible();
  await expect(page.locator('#a')).toBeHidden();
  await site.waitForMessage((x) => x.event === 'experiment_exposure');
});

test('client-side fallback: a payload later than 300 ms shows the control and logs nothing', async ({
  page,
  context,
  sites,
}) => {
  const site = await sites.start({ publish: false });
  await setCookies(context, site, { _hx_id: idIn('B') });
  site.cdn.script(`/flags/v1/${CLIENT_KEY}.json`, [{ status: 200, body: payload(), delayMs: 900 }]);
  site.staticPage(
    '/',
    shell({
      loader: 'sx',
      pre: `self.__hxf=${JSON.stringify({ client_key: CLIENT_KEY, flags_host: site.cdn.flagsHost, poll_interval_ms: 0 })};`,
      body: `<div id="a" data-hx-exp="AB-1" data-hx-variant="A">control</div>
             <div id="b" data-hx-exp="AB-1" data-hx-variant="B">treatment</div>`,
    }),
  );
  await page.goto(site.origin());
  await expect(page.locator('#a')).toBeVisible();
  await expect(page.locator('#b')).toBeHidden();
  await expect(page.locator('html')).not.toHaveClass(/hx-flags-guard/);
  // the payload arrives late and evaluates to B, but the visitor saw the control: no exposure
  await page.evaluate(() => window.hx.flags.ready());
  expect(await page.evaluate(() => window.hx.flags.getVariant('AB-1'))).toBe('B');
  await page.evaluate(() => window.hx.flush());
  await settleBriefly(page);
  expect(site.exposures()).toHaveLength(0);
  await expect(page.locator('#a')).toBeVisible();
  expect(await page.evaluate(() => window.hx.flags.stats().guardTimeouts)).toBe(1);
});

test('client-side fallback: a consent-required visitor sees the control and nothing is logged', async ({
  page,
  sites,
}) => {
  const site = await sites.start();
  site.staticPage(
    '/',
    shell({
      loader: 'sx',
      policy: { mode: 'consent_required', version: 1 },
      pre: `self.__hxf=${JSON.stringify({ client_key: CLIENT_KEY, flags_host: site.cdn.flagsHost, poll_interval_ms: 0 })};`,
      body: `<div id="a" data-hx-exp="AB-1" data-hx-variant="A">control</div>
             <div id="b" data-hx-exp="AB-1" data-hx-variant="B">treatment</div>`,
    }),
  );
  await page.goto(site.origin());
  await expect(page.locator('#a')).toBeVisible();
  await expect(page.locator('#b')).toBeHidden();
  await expect(page.locator('html')).not.toHaveClass(/hx-flags-guard/);
  await settleBriefly(page);
  expect(site.exposures()).toHaveLength(0);
  expect(site.receiver.requests).toHaveLength(0);
});

test('x.js loaded on demand: the queued template call is drained and the module registers on hx', async ({
  page,
  context,
  sites,
}) => {
  const site = await sites.start();
  await setCookies(context, site, { _hx_id: idIn('B') });
  site.page('/', (v) => serverPage(v));
  await country(page, 'US');
  await page.goto(site.origin());
  await page.waitForFunction(() => typeof window.hx.flags === 'object');
  await site.waitForMessage((x) => x.event === 'experiment_exposure');
});
