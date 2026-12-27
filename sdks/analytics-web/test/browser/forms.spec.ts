/** WEB-FR-44 and review M2: checkbox-only consent identifies one submission, nothing else. */
import { UUID_RE } from '@wrapt/analytics-core';
import { cookieNames, expect, flush, modulesReady, test } from './fixtures.ts';
import { pageHtml } from './site.ts';

const formBody = (checked: boolean) => `
  <form id="lead" data-hx-identify>
    <input type="email" name="work_email" value="jane@acme.example">
    <input name="full_name" value="Jane Doe">
    <input name="company" value="Acme">
    <input type="password" name="password" value="hunter2-secret">
    <label><input type="checkbox" data-hx-consent ${checked ? 'checked' : ''}> I agree</label>
    <button id="send" type="submit">Send</button>
  </form>`;
const noNavigate = `document.getElementById('lead').addEventListener('submit', function (e) { e.preventDefault(); });`;

for (const mode of ['consent_required', 'exempt_measurement'] as const) {
  test(`${mode}: ticked checkbox sends one form-basis identify and one $consent, nothing is stored`, async ({
    page,
    site,
  }) => {
    site.config.policy = { mode, version: 5 };
    site.page('/', pageHtml({ init: {}, body: formBody(true), script: noNavigate }));
    await page.goto(site.origin());
    await modulesReady(page);

    await page.click('#send');
    await flush(page);
    await site.waitForMessage((m) => m.type === 'identify');
    await flush(page);

    const all = site.messages();
    const identifies = all.filter((m) => m.type === 'identify');
    const evidence = all.filter((m) => m.event === '$consent');
    expect(identifies).toHaveLength(1);
    expect(evidence).toHaveLength(1);
    const [idm] = identifies;
    expect(idm?.traits).toEqual({
      email: 'jane@acme.example',
      name: 'Jane Doe',
      company: 'Acme',
      $hx_form: 'lead',
    });
    expect(idm?.context.consent).toEqual({
      analytics: 'granted',
      basis: 'form',
      ad_storage: 'denied',
      ad_user_data: 'denied',
      ad_personalization: 'denied',
    });
    expect(idm?.anonymousId).toMatch(UUID_RE);
    expect(idm?.userId).toBeUndefined();
    expect(evidence[0]?.properties).toMatchObject({
      source: 'form',
      form_id: 'lead',
      mode,
      policy_version: 5,
    });
    expect(evidence[0]?.context.harness).toMatchObject({ evidence: true });
    expect(JSON.stringify(all)).not.toContain('hunter2');

    // nothing on the device
    const names = await cookieNames(page);
    expect(names).not.toContain('_hx_consent');
    expect(names).not.toContain('_hx_id');
    expect(await page.evaluate(() => localStorage.length)).toBe(0);
    expect(site.issued).toHaveLength(0);

    // the tracker's own choice is unchanged: an ordinary event is still gated
    await page.evaluate(async () => {
      window.hx.track('ordinary');
      await window.hx.flush();
    });
    const ordinary = site.messages().filter((m) => m.event === 'ordinary');
    if (mode === 'consent_required') {
      expect(ordinary).toHaveLength(0);
    } else {
      expect(ordinary).toHaveLength(1);
      expect(ordinary[0]?.context.consent).toMatchObject({ analytics: 'exempt' });
      expect(ordinary[0]?.anonymousId).toBeUndefined();
    }
  });

  test(`${mode}: an unticked checkbox identifies nobody`, async ({ page, site }) => {
    site.config.policy = { mode, version: 5 };
    site.page('/', pageHtml({ init: {}, body: formBody(false), script: noNavigate }));
    await page.goto(site.origin());
    await modulesReady(page);
    await page.click('#send');
    await flush(page);
    expect(
      site.messages().filter((m) => m.type === 'identify' || m.event === '$consent'),
    ).toHaveLength(0);
  });
}

test('full mode: the form identifies through the normal path with the visitor ID', async ({
  page,
  context,
  site,
}) => {
  const id = '0190a3b4-5c6d-7e8f-9a0b-1c2d3e4f5a6b';
  site.config.policy = { mode: 'full', version: 1 };
  site.page('/', pageHtml({ init: {}, body: formBody(false), script: noNavigate }));
  await context.addCookies([{ name: '_hx_id', value: id, url: site.origin() }]);
  await page.goto(site.origin());
  await modulesReady(page);
  await page.click('#send');
  await flush(page);
  const m = await site.waitForMessage((x) => x.type === 'identify');
  expect(m.anonymousId).toBe(id);
  expect(m.context.consent).toMatchObject({ analytics: 'not_required' });
  expect(m.context.consent?.basis).toBeUndefined();
  expect(site.messages().some((x) => x.event === '$consent')).toBe(false);
});
