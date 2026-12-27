import { expect, modulesReady, test } from './fixtures.ts';
import { pageHtml } from './site.ts';

const body = `
  <form id="newsletter"><button id="sub" type="button" data-track="subscribe">  Subscribe   today </button></form>
  <a id="dl" href="/files/report.pdf">Download the report</a>
  <a id="out" href="https://partner.example/docs/start">Partner docs</a>
  <input id="secret" data-track="field" value="my-secret-value">`;
const noNavigate = `document.addEventListener('click', function (e) { e.preventDefault(); });`;

test('clicks produce $click with the expected properties; the modules load once', async ({
  page,
  context,
  site,
}) => {
  site.config.policy = { mode: 'full', version: 1 };
  site.page('/', pageHtml({ init: {}, body, script: noNavigate }));
  await context.addCookies([
    { name: '_hx_id', value: '0190a3b4-5c6d-7e8f-9a0b-1c2d3e4f5a6b', url: site.origin() },
  ]);
  await page.goto(site.origin());
  await modulesReady(page);
  expect(site.hits['a.js']).toBe(1);
  expect(site.hits['f.js']).toBe(1);

  await page.click('#sub');
  await page.click('#dl');
  await page.click('#out');
  await page.click('#secret');
  await page.evaluate(() => window.hx.flush());
  const clicks = await site.waitForCount(4, (m) => m.event === '$click');
  const byId = (id: string) =>
    clicks.find((m) => (m.properties as { el_id?: string }).el_id === id)?.properties;
  expect(byId('sub')).toEqual({
    tag: 'button',
    el_id: 'sub',
    data_track: 'subscribe',
    text: 'Subscribe today',
    form_id: 'newsletter',
  });
  expect(byId('dl')).toEqual({
    tag: 'a',
    el_id: 'dl',
    text: 'Download the report',
    link_host: 'localhost',
    link_path: '/files/report.pdf',
    outbound: false,
    download: true,
  });
  expect(byId('out')).toMatchObject({
    link_host: 'partner.example',
    link_path: '/docs/start',
    outbound: true,
    download: false,
  });
  expect(JSON.stringify(site.messages())).not.toContain('my-secret-value');
});

test('mode app does not load the modules', async ({ page, site }) => {
  site.config.policy = { mode: 'full', version: 1 };
  site.page('/', pageHtml({ init: { mode: 'app' }, body }));
  await page.goto(site.origin());
  await page.evaluate(() => window.hx.flush());
  expect(site.hits['a.js']).toBeUndefined();
  expect(site.hits['f.js']).toBeUndefined();
});
