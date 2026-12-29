import { randomUUID } from 'node:crypto';
import { expect, type APIRequestContext } from '@playwright/test';

export const SERVER = process.env.WRAPT_E2E_API_URL ?? 'http://127.0.0.1:18083';
/** A network of the documentation, which the server's test table has in Germany. */
const VISITOR = '192.0.2.10';

/**
 * What the tracker on `host` sends for a visitor who agreed in the cookie banner; the site forwards
 * `/_hx/`. Each call is another visitor.
 */
export async function track(
  request: APIRequestContext,
  host: string,
  writeKey: string,
  path: string,
  message: Record<string, unknown> = { type: 'page' },
): Promise<void> {
  const headers = { 'X-Wrapt-Site-Host': host, 'X-Wrapt-Visitor-Address': VISITOR };
  // The collector reads a new site within seconds; until then nobody has this address.
  await expect
    .poll(async () => (await request.get(`${SERVER}/_hx/s.js`, { headers })).status(), {
      timeout: 60_000,
    })
    .toBe(200);
  const now = new Date().toISOString();
  const sent = await request.post(`${SERVER}/_hx/e`, {
    headers: { ...headers, 'Content-Type': 'text/plain' },
    data: JSON.stringify({
      writeKey,
      sentAt: now,
      batch: [
        {
          ...message,
          messageId: randomUUID(),
          timestamp: now,
          anonymousId: randomUUID(),
          context: {
            library: { name: 'wrapt-web', version: '0.0.0' },
            consent: { analytics: 'granted' },
            page: { path, url: `https://${host}${path}`, title: 'Pricing' },
          },
        },
      ],
    }),
  });
  expect(sent.status(), await sent.text()).toBe(202);
}
