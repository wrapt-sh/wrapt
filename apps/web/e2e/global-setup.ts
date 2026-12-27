import { chromium, type FullConfig } from '@playwright/test';
import { mkdirSync } from 'node:fs';
import { dirname } from 'node:path';
import { submitSignInForm } from './support/sign-in.ts';
import { MAYA, MAYA_STATE, TOM, TOM_STATE } from './support/users.ts';

/**
 * Signs Maya and Tom in once each through the login page (Email and Password, as a person does) and saves their
 * `storageState`. Only the sign-in journey runs the flow itself: `/auth/*` shares the
 * `anonymous_auth` rate-limit bucket and every request here comes from 127.0.0.1 (plan D20).
 */
export default async function globalSetup(config: FullConfig): Promise<void> {
  const baseURL = config.projects[0]?.use.baseURL;
  if (baseURL === undefined) throw new Error('baseURL is not configured');
  const browser = await chromium.launch();
  try {
    for (const [user, path] of [
      [MAYA, MAYA_STATE],
      [TOM, TOM_STATE],
    ] as const) {
      mkdirSync(dirname(path), { recursive: true });
      const context = await browser.newContext({ baseURL });
      const page = await context.newPage();
      await page.goto('/login');
      await submitSignInForm(page, user);
      // The sign-in answers with the return path (`/`) and sets the session cookie on that
      // answer; the page then navigates there, so the navigation's commit is all this needs. Waiting for `load` also waited for
      // the SPA's first cold Vite transform, which once ran past 30 s with no journey started.
      await page.waitForURL((url) => url.pathname === '/', { waitUntil: 'commit' });
      await context.storageState({ path });
      await context.close();
    }
  } finally {
    await browser.close();
  }
}
