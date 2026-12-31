import { expect, test } from '@playwright/test';

/**
 * Setup from an empty database, "Just me, on this computer" (plan OV6a T15, ADR-0120, ADR-0130).
 * Runs against its own server (public origin `http://localhost:15174`),
 * so the only way in is the local proof: no link, no code, no password.
 */
const PUBLIC_ORIGIN = 'http://localhost:15174';
const OTHER_SPELLING = 'http://127.0.0.1:15174';
/** The web app and the server have no plugins (`dev/e2e.sh`): setup does not ask about them. */
const CORE = process.env.WRAPT_E2E_CORE === '1';

test('setup on this computer, then the local owner is signed in without a form', async ({
  page,
  browser,
}) => {
  // 1. The Start screen shows: no sign-in page, no command to run.
  await page.goto('/');
  await expect(page).toHaveURL((url) => url.pathname === '/setup');
  await expect(page.getByRole('radio', { name: /Set up a new Wrapt/ })).toBeVisible();
  await expect(page.getByText('wrapt-server')).toHaveCount(0);

  // 2. The questions (ADR-0130): how Wrapt is used, what it includes, the AI accounts. Nobody is
  // signed in and nothing exists until "Set up Wrapt".
  await page.getByRole('radio', { name: /Set up a new Wrapt/ }).click();
  await page.getByRole('button', { name: 'Continue' }).click();
  await page.getByRole('radio', { name: /Just me, on this (Mac|PC|computer)/ }).click();
  await expect(
    page.getByText(/^Agents work in folders on this (Mac|PC|computer) as you/),
  ).toBeVisible();
  await page.getByRole('button', { name: 'Continue' }).click();
  if (!CORE) {
    await expect(page.getByRole('heading', { name: 'What should Wrapt include?' })).toBeVisible();
    await page.getByRole('button', { name: 'Continue with 3 plugins' }).click();
  }
  await expect(page.getByRole('heading', { name: 'Connect your AI accounts' })).toBeVisible();
  expect((await page.request.get('/api/v1/bootstrap')).status()).toBe(401);

  // 3. The list. Folders turn on when this server can run them; when they cannot start, the step
  // waits and offers to go on without them.
  await page.getByRole('button', { name: 'Set up Wrapt' }).click();
  const done = page.getByRole('heading', { name: /^Wrapt is set up on this (Mac|PC|computer)$/ });
  const without = page.getByRole('button', { name: 'Continue without it' });
  await expect(done.or(without)).toBeVisible({ timeout: 150_000 });
  if (await without.isVisible()) await without.click();
  await expect(done).toBeVisible();
  expect((await page.request.get('/api/v1/bootstrap')).status()).toBe(200);
  await page.getByRole('button', { name: 'Continue' }).click();

  // 4. The first project: no way on without a name, and a reload keeps it.
  const name = page.getByLabel('Name');
  await expect(name).toBeVisible();
  await name.fill('');
  await expect(page.getByRole('button', { name: 'Continue' })).toBeDisabled();
  await name.fill('Northwind');
  await page.reload();
  await expect(page.getByLabel('Name')).toHaveValue('Northwind');
  await expect(page.getByText('Sample data')).toHaveCount(0);
  await page.getByRole('button', { name: 'Continue' }).click();

  // 5. Done says what the server has, and setup is complete.
  await expect(page.getByRole('heading', { name: 'Wrapt is ready' })).toBeVisible();
  await expect(page.getByText('Northwind')).toBeVisible();
  await page.getByRole('button', { name: 'Open Wrapt' }).click();
  await expect(page).toHaveURL((url) => url.pathname === '/');
  const enabled = (await (await page.request.get('/api/v1/plugins')).json()) as {
    items: { id: string; kind: string; core: boolean; state: string }[];
  };
  expect(
    enabled.items
      .filter((p) => p.kind === 'module' && !p.core && p.state === 'enabled')
      .map((p) => p.id)
      .sort(),
  ).toEqual(CORE ? [] : ['boards', 'notes', 'tasks']);

  // 6. Later visits from this computer sign in the same way (plan D7). This server has no web
  // directory (Vite serves the SPA), so `/` ends on the server's own sign-in page, which offers one
  // button, "Continue on this computer": no password, code or link. The SPA's `/login` page, the
  // one a served web directory sends people to, signs in with no button at all.
  const again = await browser.newContext({ baseURL: PUBLIC_ORIGIN });
  try {
    const second = await again.newPage();
    await second.goto('/');
    await second.getByRole('button', { name: 'Continue on this computer' }).click();
    await expect(second).toHaveURL((url) => url.pathname === '/');
    await expect
      .poll(async () => (await again.request.get('/api/v1/bootstrap')).status())
      .toBe(200);
  } finally {
    await again.close();
  }
  const spa = await browser.newContext({ baseURL: PUBLIC_ORIGIN });
  try {
    const login = await spa.newPage();
    await login.goto('/login');
    await expect(login).toHaveURL((url) => url.pathname === '/');
    await expect(
      login.getByRole('button', { name: /sign in|continue on this computer/i }),
    ).toHaveCount(0);
    await expect.poll(async () => (await spa.request.get('/api/v1/bootstrap')).status()).toBe(200);
  } finally {
    await spa.close();
  }

  // 7. The same server under another spelling of the address is not the public origin: no session.
  const other = await browser.newContext({ baseURL: OTHER_SPELLING });
  try {
    const third = await other.newPage();
    await third.goto('/');
    await expect(third).not.toHaveURL((url) => url.pathname === '/');
    expect((await other.request.get('/api/v1/bootstrap')).status()).toBe(401);
  } finally {
    await other.close();
  }
});
