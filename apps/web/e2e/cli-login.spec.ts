import { expect, test } from '@playwright/test';
import { apiServer, runCli, startCli } from './support/cli.ts';
import { confirmWithPassword } from './support/sign-in.ts';
import { MAYA, MAYA_STATE } from './support/users.ts';

// The CLI keeps its token in the OS keychain, so this journey runs in CI only; on a Mac it would
// write to the developer's login keychain. Opt in with WRAPT_E2E_CLI=1.
test.skip(process.env.WRAPT_E2E_CLI !== '1', 'set WRAPT_E2E_CLI=1 to run the keychain journey');

test.use({ storageState: MAYA_STATE });

test('CLI login in the browser, then whoami (KR9 checklist, ADR-0012)', async ({ page }) => {
  test.setTimeout(90_000);
  const server = apiServer();

  const login = startCli(['auth', 'login', '--no-browser', '--server', server]);
  try {
    // The CLI prints the authorization URL and waits for the browser.
    await expect
      .poll(() => /https?:\/\/\S+/.exec(login.output())?.[0] ?? '', { timeout: 20_000 })
      .not.toBe('');
    const authorizeUrl = /https?:\/\/\S+/.exec(login.output())?.[0] ?? '';
    await page.goto(authorizeUrl);

    // A session older than 15 minutes asks for a fresh sign-in first: a password session gets the
    // step-up page, which asks for the password again.
    const consent = page.getByRole('button', { name: 'Allow' });
    const again = page.getByRole('link', { name: 'Sign in again' });
    await expect(consent.or(again)).toBeVisible();
    if (await again.isVisible()) {
      await again.click();
      await confirmWithPassword(page, MAYA);
    }
    await consent.click();

    expect(await login.done).toBe(0);
  } finally {
    login.kill();
  }

  const who = await runCli(['whoami', '--server', server, '--format', 'json']);
  expect(who.code, who.output).toBe(0);
  const me = JSON.parse(who.output) as {
    kind: string;
    user: { id: string; handle: string; display_name: string; role: string };
  };
  expect(me.kind).toBe('pat');
  expect(me.user).toMatchObject({
    id: '0192f000-0000-7000-8000-00000000d001',
    handle: '@maya',
    display_name: MAYA.name,
    role: 'admin',
  });

  // Logout deletes only this origin's entry.
  const out = await runCli(['auth', 'logout', '--server', server]);
  expect(out.code, out.output).toBe(0);
});
