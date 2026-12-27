import { test as base, expect, type Page } from '@playwright/test';
import { Site } from './site.ts';

export interface HxApi {
  init(options: Record<string, unknown>): void;
  track(event: string, props?: Record<string, unknown>): void;
  page(props?: Record<string, unknown>): void;
  identify(userId: string, traits?: Record<string, unknown>): void;
  group(type: string, key: string, traits?: Record<string, unknown>): void;
  consent(choice: Record<string, boolean>, options?: Record<string, unknown>): void;
  reset(): void;
  flush(): Promise<void>;
}

declare global {
  interface Window {
    hx: HxApi;
    __hxModulesDone?: boolean;
  }
}

/**
 * `site` is per test, not per worker: when Playwright closes a page, the tracker's pagehide
 * handler sends `$pageleave` (and queued events) with `sendBeacon`, and Firefox delivers that
 * beacon from its parent process after the context has closed. On a shared site it would land in
 * the next test's receiver; on a per-test site (fresh ephemeral port) it hits an old, closed one.
 */
export const test = base.extend<{ site: Site }>({
  site: [
    // eslint-disable-next-line no-empty-pattern -- Playwright requires a destructured first argument
    async ({}, use) => {
      const site = await Site.start();
      await use(site);
      await site.close();
    },
    { scope: 'test' },
  ],
});

export { expect };

export async function flush(page: Page): Promise<void> {
  await page.evaluate(() => window.hx.flush());
}

/** Waits until the core-injected module scripts (`a.js`, `f.js`) have loaded and registered. */
export async function modulesReady(page: Page): Promise<void> {
  await page.waitForFunction(() => window.__hxModulesDone === true);
}

export async function cookieNames(page: Page): Promise<string[]> {
  return (await page.context().cookies()).map((c) => c.name);
}
