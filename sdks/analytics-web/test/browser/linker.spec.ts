import { expect, flush, test } from './fixtures.ts';
import { pageHtml } from './site.ts';

test('the linker carries the ID across localhost and 127.0.0.1 and is stripped from the address bar', async ({
  page,
  context,
  site,
}) => {
  const id = '0190a3b4-5c6d-7e8f-9a0b-1c2d3e4f5a6b';
  site.config.policy = { mode: 'full', version: 1 };
  const other = site.origin('127.0.0.1');
  const init = { autocapture: false, forms: false, crossDomain: ['127.0.0.1'] };
  site.page(
    '/',
    pageHtml({ init, body: `<a id="x" href="${other}/landing?utm_source=blog">go</a>` }),
  );
  site.page('/landing', pageHtml({ init, body: '<h1>Landing</h1>' }));
  await context.addCookies([{ name: '_hx_id', value: id, url: site.origin() }]);
  await page.goto(site.origin());

  // the token is computed asynchronously: press on the link until it is decorated
  await expect
    .poll(async () => {
      await page.dispatchEvent('#x', 'pointerdown');
      return page.getAttribute('#x', 'href');
    })
    .toContain('_hxl=');
  const href = (await page.getAttribute('#x', 'href')) as string;
  const token = new URL(href).searchParams.get('_hxl') as string;
  expect(token.startsWith(`${id}.`)).toBe(true);
  expect(new URL(href).searchParams.get('utm_source')).toBe('blog');

  await page.click('#x');
  await page.waitForURL(`${other}/landing**`);
  // adopted, then stripped from the address bar
  await expect.poll(() => new URL(page.url()).searchParams.has('_hxl')).toBe(false);
  expect(new URL(page.url()).searchParams.get('utm_source')).toBe('blog');

  await flush(page);
  const m = await site.waitForMessage(
    (x) => x.type === 'page' && x.context.page?.path === '/landing',
  );
  expect(m.anonymousId).toBe(id);
  // the edge set the cookie of the second origin from the adopted ID
  await expect
    .poll(async () => (await context.cookies(other)).find((c) => c.name === '_hx_id')?.value)
    .toBe(id);
});

test('a link to a host that is not configured is not decorated', async ({
  page,
  context,
  site,
}) => {
  site.config.policy = { mode: 'full', version: 1 };
  const init = { autocapture: false, forms: false, crossDomain: ['127.0.0.1'] };
  site.page('/', pageHtml({ init, body: '<a id="y" href="https://elsewhere.example/p">out</a>' }));
  await context.addCookies([
    { name: '_hx_id', value: '0190a3b4-5c6d-7e8f-9a0b-1c2d3e4f5a6b', url: site.origin() },
  ]);
  await page.goto(site.origin());
  await page.waitForTimeout(300); // let the token be computed; there is nothing to wait for otherwise
  await page.dispatchEvent('#y', 'pointerdown');
  expect(await page.getAttribute('#y', 'href')).toBe('https://elsewhere.example/p');
});
