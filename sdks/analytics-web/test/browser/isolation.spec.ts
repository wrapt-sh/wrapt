/**
 * Test isolation: a closed page's `sendBeacon` may be delivered after the context has closed
 * (Firefox does this from its parent process). Every test therefore gets its own site on a fresh
 * port, so such a late request hits an old, closed origin and never reaches the next test's
 * receiver.
 */
import { expect, test } from './fixtures.ts';
import { pageHtml } from './site.ts';

test.describe.serial('late beacons of a closed page', () => {
  let previousOrigin = '';

  test('a page on the first site', async ({ page, site }) => {
    site.page('/', pageHtml({ init: { autocapture: false, forms: false } }));
    await page.goto(site.origin());
    previousOrigin = site.origin();
    expect(previousOrigin).not.toBe('');
  });

  test('a late request to the previous site does not reach this site', async ({ site }) => {
    expect(previousOrigin).not.toBe('');
    const message = {
      type: 'track',
      event: 'late_beacon',
      messageId: '0190a3b4-5c6d-7e8f-9a0b-1c2d3e4f5a6b',
      anonymousId: '0190a3b4-5c6d-7e8f-9a0b-1c2d3e4f5a6c',
      timestamp: '2026-10-26T10:00:00.000Z',
      properties: {},
      context: { consent: { analytics: 'granted' } },
    };
    // ECONNREFUSED (the old site is closed) is the expected outcome
    await fetch(`${previousOrigin}/_hx/e`, {
      method: 'POST',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify({ key: 'pk_test_example', batch: [message] }),
    }).catch(() => undefined);
    await new Promise((resolve) => setTimeout(resolve, 300));
    expect(site.receiver.requests).toHaveLength(0);
    expect(site.issued).toHaveLength(0);
  });
});
