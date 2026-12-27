/**
 * ADR-0068 conformance: a consent-required page without the mirror never reaches the receiver, so
 * the edge never gets the chance to issue `_hx_id`. A positive control proves the wrapt would see a
 * leak.
 */
import { cookieNames, expect, flush, test } from './fixtures.ts';
import { pageHtml } from './site.ts';

const body = `<h1>Pricing</h1>
  <a id="go" href="/second">second</a>
  <form id="f" onsubmit="return false"><input name="email" value="jane@acme.example"><button id="s">Send</button></form>
  <div style="height:3000px"></div>`;

test('consent_required without the mirror: no request, no Set-Cookie, also after interactions and a navigation', async ({
  page,
  site,
}) => {
  site.config.policy = { mode: 'consent_required', version: 1 };
  site.page('/', pageHtml({ init: { crossDomain: ['127.0.0.1'] }, body }));
  site.page('/second', pageHtml({ init: {}, body: '<h1>Second</h1>' }));
  await page.goto(site.origin());

  await page.evaluate(async () => {
    window.hx.track('signup_started', { plan: 'pro' });
    window.hx.identify('user-1', { email: 'jane@acme.example' });
    window.hx.group('account', 'acme');
    history.pushState({}, '', '/pricing/team');
    window.scrollTo(0, 800);
    await window.hx.flush();
  });
  await page.click('#s');
  await page.click('#go');
  await page.waitForURL('**/second');
  await flush(page);
  await page.waitForLoadState('networkidle');

  expect(site.receiver.requests).toHaveLength(0);
  expect(site.issued).toHaveLength(0);
  expect(await cookieNames(page)).not.toContain('_hx_id');
  expect(await cookieNames(page)).not.toContain('_hx_sid');
  expect(await page.evaluate(() => localStorage.length)).toBe(0);
});

test('positive control: with analytics granted in the mirror the same page does reach the receiver', async ({
  page,
  context,
  site,
}) => {
  site.config.policy = { mode: 'consent_required', version: 1 };
  site.page('/', pageHtml({ init: {}, body }));
  await context.addCookies([
    {
      name: '_hx_consent',
      value: encodeURIComponent('a=1;as=0;aud=0;ap=0;v=1'),
      url: site.origin(),
    },
  ]);
  await page.goto(site.origin());
  await flush(page);
  await site.waitForMessage((m) => m.type === 'page');
  expect(site.issued).toHaveLength(1);
  expect(await cookieNames(page)).toContain('_hx_id');
});
