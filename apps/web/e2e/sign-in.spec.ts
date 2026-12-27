import { expect, test } from '@playwright/test';
import { expectNoSeriousA11yViolations } from './support/a11y.ts';
import { submitSignInForm } from './support/sign-in.ts';
import { MAYA } from './support/users.ts';

// This journey signs in through the login form itself, so it starts with no saved session.
test.use({ storageState: { cookies: [], origins: [] } });

test('@SHL-FR-01 @SHL-FR-05 sign-in, bootstrap and the shell with the Tasks module', async ({
  page,
}) => {
  // Only a 200 counts: the first bootstrap call of an anonymous visit is a 401.
  const bootstrapped = page.waitForResponse(
    (r) => new URL(r.url()).pathname === '/api/v1/bootstrap' && r.status() === 200,
  );

  await page.goto('/');
  await expect(page).toHaveURL(/\/(auth\/)?login/);
  await submitSignInForm(page, MAYA);

  await expect(page).toHaveURL((url) => url.pathname === '/');
  await bootstrapped;

  const banner = page.getByRole('banner');
  await expect(banner.getByRole('button', { name: `Account menu ${MAYA.initials}` })).toBeVisible();
  // The module appears in the module rail once bootstrap lists `tasks` (plan D19).
  await expect(
    banner.getByRole('navigation', { name: 'Modules' }).getByRole('link', { name: 'Tasks' }),
  ).toBeVisible();

  // No environment banner; the logo shows the environment.
  await expect(banner.getByRole('link', { name: 'Dev (Wrapt)' })).toBeVisible();
  await expect(
    page.getByText('Sample data: people, companies and numbers are invented'),
  ).toHaveCount(0);

  await expectNoSeriousA11yViolations(page);
});

test('the development sign-in is gone and a wrong password is refused', async ({
  page,
  request,
}) => {
  // The route was removed (ADR-0009): nothing signs anyone in without a credential.
  const gone = await request.post('/auth/dev/sign-in', {
    form: { user: MAYA.id, return: '/' },
    maxRedirects: 0,
  });
  expect(gone.status()).toBe(404);

  await page.goto('/login');
  await submitSignInForm(page, { email: MAYA.email, password: 'not-the-password-example' });
  await expect(page.getByText('The email address or password is not right.')).toBeVisible();
  await expect(page).toHaveURL(/\/login/);
});
