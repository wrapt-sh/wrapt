import { mkdtempSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { chromium, type Browser, type Page } from 'playwright';
import { createServer, type ViteDevServer } from 'vite';
import { afterAll, beforeAll, describe, expect, it } from 'vitest';

/**
 * `pnpm dev:mock` smoke test (plan D22, 4.7): starts the real Vite dev server in `mock` mode and
 * drives Chromium through real document navigations. MSW cannot intercept a navigation, so
 * `/auth/login` is the SPA's mock sign-in page here; the worker answers every API call.
 *
 * Needs Chromium: `pnpm --filter @wrapt/ui exec playwright install chromium`. It is part of the
 * `node` project (`test:unit`), but CI's `checks` job has no browser, so without Chromium the
 * test is skipped unless `WRAPT_E2E=1`; the `browser` job installs Chromium and runs this file
 * with `WRAPT_E2E=1`, where a missing browser fails. The router plugin is already off under
 * Vitest (see vite.config.ts), so no generated file is rewritten.
 */
const configFile = fileURLToPath(new URL('../vite.config.ts', import.meta.url));

/** CI's browser job sets it: the test must run there. */
const required = process.env['WRAPT_E2E'] === '1';
const launched: Browser | Error = await chromium.launch().then(
  (b) => b,
  (error: unknown) => (error instanceof Error ? error : new Error(String(error))),
);

describe.skipIf(launched instanceof Error && !required)(
  'pnpm dev:mock (real document navigations)',
  () => {
    let server: ViteDevServer | undefined;
    const browser: Browser | undefined = launched instanceof Error ? undefined : launched;
    let origin = '';
    // A private dependency cache: no clash with a dev server or Storybook running on the same checkout.
    const cacheDir = mkdtempSync(join(tmpdir(), 'dev-mock-vite-'));

    beforeAll(async () => {
      server = await createServer({
        configFile,
        mode: 'mock',
        logLevel: 'error',
        cacheDir,
        server: { port: 0, strictPort: false, hmr: false },
      });
      await server.listen();
      const address = server.httpServer?.address();
      if (address === null || address === undefined || typeof address === 'string') {
        throw new Error('The Vite dev server did not report a port');
      }
      origin = `http://localhost:${String(address.port)}`;
      if (launched instanceof Error) {
        throw new Error(
          'Chromium is not installed. Run: pnpm --filter @wrapt/ui exec playwright install chromium. ' +
            `Playwright said: ${launched.message}`,
          { cause: launched },
        );
      }
    }, 120_000);

    afterAll(async () => {
      await browser?.close();
      await server?.close();
      rmSync(cacheDir, { recursive: true, force: true });
    });

    const path = (page: Page) => new URL(page.url()).pathname;

    it('sends an anonymous visit to sign-in, signs in as Maya, returns, and signs out', async () => {
      if (!browser) throw new Error('no browser');
      const context = await browser.newContext();
      const page = await context.newPage();
      const logs: string[] = [];
      page.on('console', (m) => logs.push(`console ${m.type()}: ${m.text()}`));
      page.on('pageerror', (e) => logs.push(`pageerror: ${e.message}`));
      try {
        // 1. Any app path while signed out: bootstrap answers 401 and the app goes to sign-in.
        await page.goto(`${origin}/settings/sessions`);
        await page.waitForURL(/\/auth\/login\?return=%2Fsettings%2Fsessions$/, { timeout: 60_000 });
        await page.getByRole('heading', { name: 'Sign in to Wrapt' }).waitFor();

        // 2. Sign in as Maya through the form: back at /settings/sessions with the session list and
        // her account menu.
        await page.getByLabel('Email').fill('maya@wrapt.example');
        await page.getByLabel('Password', { exact: true }).fill('mock-password-example');
        await page.getByRole('button', { name: 'Sign in', exact: true }).click();
        await page.waitForURL(`${origin}/settings/sessions`, { timeout: 60_000 });
        const trigger = page.getByRole('button', { name: 'Account menu ML' });
        await trigger.waitFor({ timeout: 60_000 });
        expect(path(page)).toBe('/settings/sessions');
        await page.getByRole('table', { name: 'Your sessions' }).waitFor({ timeout: 60_000 });

        // 3. Sign out from the account menu: back on the sign-in page, session gone.
        await trigger.click();
        await page.getByRole('menuitem', { name: 'Sign out' }).click();
        await page.waitForURL(`${origin}/auth/login`, { timeout: 60_000 });
        await page.getByRole('heading', { name: 'Sign in to Wrapt' }).waitFor();

        // The session is gone: an app path goes to sign-in again.
        await page.goto(`${origin}/`);
        await page.waitForURL(/\/auth\/login\?return=%2F$/, { timeout: 60_000 });
      } catch (error) {
        // The browser's side of the story, for a failure in CI.
        console.log(`dev:mock smoke test failed at ${page.url()}\n${logs.join('\n')}`);
        throw error;
      } finally {
        await context.close();
      }
    }, 180_000);
  },
);
