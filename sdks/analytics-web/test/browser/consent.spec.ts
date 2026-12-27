import { cookieNames, expect, flush, test } from './fixtures.ts';
import { pageHtml } from './site.ts';

const init = { autocapture: false, forms: false };

test('consent_required: grant releases the held pageview, the edge issues _hx_id, withdrawal deletes cookies', async ({
  page,
  site,
}) => {
  site.config.policy = { mode: 'consent_required', version: 7 };
  site.page('/', pageHtml({ init }));
  await page.goto(site.origin());

  // before a decision nothing is sent
  await page.evaluate(() => {
    window.hx.track('before_grant');
  });
  await flush(page);
  expect(site.receiver.requests).toHaveLength(0);

  // grant: evidence first, then the held pageview and the event; no ID yet (the edge issues it)
  await page.evaluate(async () => {
    window.hx.consent({ analytics: true });
    await window.hx.flush();
  });
  await site.waitForMessage((m) => m.type === 'page');
  const names = await cookieNames(page);
  expect(names).toContain('_hx_consent');
  expect(names).toContain('_hx_id');
  expect(site.issued).toHaveLength(1);
  const id = site.issued[0]?.id as string;
  const evidence = site.messages().filter((m) => m.event === '$consent');
  expect(evidence).toHaveLength(1);
  expect(evidence[0]?.context.harness).toMatchObject({ evidence: true });
  expect(evidence[0]?.anonymousId).toBeUndefined();
  expect(evidence[0]?.properties).toMatchObject({
    mode: 'consent_required',
    policy_version: 7,
    source: 'api',
  });
  const held = site.messages().find((m) => m.event === 'before_grant');
  expect(held?.context.consent).toMatchObject({ analytics: 'granted' });

  // the next event carries the issued ID
  await page.evaluate(async () => {
    window.hx.track('after_grant');
    await window.hx.flush();
  });
  const after = await site.waitForMessage((m) => m.event === 'after_grant');
  expect(after.anonymousId).toBe(id);
  expect(after.context.consent).toMatchObject({ analytics: 'granted' });

  // withdrawal: the evidence record carries the pre-change ID, cookies are deleted, nothing else follows
  await page.evaluate(async () => {
    window.hx.consent({ analytics: false });
    window.hx.track('after_withdrawal');
    await window.hx.flush();
  });
  const withdrawal = await site.waitForCount(
    2,
    (m) => m.event === '$consent' && m.context.harness?.evidence === true,
  );
  expect(withdrawal[1]?.anonymousId).toBe(id);
  expect(withdrawal[1]?.properties).toMatchObject({ current: { analytics: 'denied' } });
  const after2 = await cookieNames(page);
  expect(after2).not.toContain('_hx_id');
  expect(after2).not.toContain('_hx_sid');
  expect(after2).toContain('_hx_consent');
  await flush(page);
  expect(site.messages().some((m) => m.event === 'after_withdrawal')).toBe(false);
  expect(site.issued).toHaveLength(1);
});

test('consent_required: a first-time denial sends one ID-less evidence record and no cookie is issued', async ({
  page,
  site,
}) => {
  site.config.policy = { mode: 'consent_required', version: 2 };
  site.page('/', pageHtml({ init }));
  await page.goto(site.origin());
  await page.evaluate(async () => {
    window.hx.track('ignored');
    window.hx.consent({ analytics: false });
    await window.hx.flush();
  });
  await site.waitForMessage((m) => m.event === '$consent');
  await flush(page);
  expect(site.messages()).toHaveLength(1);
  expect(site.messages()[0]?.anonymousId).toBeUndefined();
  expect(site.issued).toHaveLength(0);
  expect(await cookieNames(page)).not.toContain('_hx_id');
});

test('exempt_measurement: cookieless before a decision (no ID, none issued), silent after denial', async ({
  page,
  site,
}) => {
  site.config.policy = { mode: 'exempt_measurement', version: 1 };
  site.page('/', pageHtml({ init }));
  await page.goto(site.origin());
  await page.evaluate(async () => {
    window.hx.track('exempt_event');
    await window.hx.flush();
  });
  const m = await site.waitForMessage((x) => x.event === 'exempt_event');
  expect(m.anonymousId).toBeUndefined();
  expect(m.context.consent).toMatchObject({ analytics: 'exempt' });
  expect(site.issued).toHaveLength(0);
  expect(await page.evaluate(() => localStorage.length)).toBe(0);

  await page.evaluate(async () => {
    window.hx.consent({ analytics: false });
    window.hx.track('after_denial');
    await window.hx.flush();
  });
  await site.waitForMessage((x) => x.event === '$consent');
  expect(site.messages().some((x) => x.event === 'after_denial')).toBe(false);
});

test('GPC forces the ad signals to denied', async ({ page, site }) => {
  await page.addInitScript(() => {
    Object.defineProperty(navigator, 'globalPrivacyControl', { value: true });
  });
  site.config.policy = { mode: 'full', version: 1 };
  site.page('/', pageHtml({ init }));
  await page.goto(site.origin());
  await flush(page);
  await site.waitForMessage((m) => m.type === 'page');
  const m = site.messages().find((x) => x.type === 'page');
  expect(m?.context.consent).toMatchObject({
    ad_storage: 'denied',
    ad_user_data: 'denied',
    ad_personalization: 'denied',
  });
});
