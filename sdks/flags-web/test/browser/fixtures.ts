import { test as base, expect, type BrowserContext, type Page } from '@playwright/test';
import { Site, type SiteOptions } from './site.ts';

export interface Sites {
  /** Starts the per-test site; pass options before the first use. */
  start(opts?: SiteOptions): Promise<Site>;
}

/**
 * A site is per test, not per worker: a closed page's `sendBeacon` is delivered after the context
 * has closed in Firefox, and on a shared site it would land in the next test's receiver.
 */
export const test = base.extend<{ sites: Sites }>({
  sites: [
    // eslint-disable-next-line no-empty-pattern -- Playwright requires a destructured first argument
    async ({}, use) => {
      const started: Site[] = [];
      await use({
        async start(opts) {
          const site = await Site.start(opts);
          started.push(site);
          return site;
        },
      });
      for (const s of started) await s.close();
    },
    { scope: 'test' },
  ],
});

export { expect };

/** Adds request headers to the page's own document requests only (the CDN is cross-origin: custom
 * headers there would force a CORS preflight that the CDN does not allow). */
export async function documentHeaders(page: Page, headers: Record<string, string>): Promise<void> {
  await page.route(
    (url) => url.hostname === 'localhost',
    async (route) => {
      const req = route.request();
      if (req.resourceType() !== 'document') {
        await route.continue();
        return;
      }
      await route.continue({ headers: { ...req.headers(), ...headers } });
    },
  );
}

export const country = (page: Page, cc: string): Promise<void> =>
  documentHeaders(page, { 'CloudFront-Viewer-Country': cc });

export async function setCookies(
  context: BrowserContext,
  site: Site,
  cookies: Record<string, string>,
): Promise<void> {
  await context.addCookies(
    Object.entries(cookies).map(([name, value]) => ({ name, value, url: site.origin() })),
  );
}

export async function cookieNames(page: Page): Promise<string[]> {
  return (await page.context().cookies()).map((c) => c.name);
}

/** Lets late events arrive before asserting that none did (bounded, never an open-ended sleep). */
export async function settleBriefly(page: Page, ms = 700): Promise<void> {
  await page.waitForTimeout(ms);
}

declare global {
  interface Window {
    hx: {
      flush(): Promise<void>;
      consent(choice: Record<string, boolean>): void;
      flags: {
        ready(): Promise<void>;
        isOn(key: string): boolean;
        getValue(key: string, fallback: unknown): unknown;
        getVariant(key: string): string | undefined;
        track(key: string): void;
        stats(): Record<string, unknown>;
      };
    };
  }
}
