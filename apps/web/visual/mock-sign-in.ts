import type { Page } from '@playwright/test';

/** The emails of the mock people the visual specs sign in as (`src/mocks/fixtures.ts`). */
const MOCK_EMAILS: Readonly<Record<string, string>> = {
  'Maya Lind': 'maya@wrapt.example',
  'Tom Becker': 'tom@wrapt.example',
  'Priya Rao': 'priya.rao@wrapt.example',
  'Gwen Hart': 'gwen@wrapt.example',
  'Ines Moreau': 'ines@wrapt.example',
};

/** Fills the mock login form (the real form's Email and Password) as `person` and submits it. */
export async function signInAs(page: Page, person: string): Promise<void> {
  const email = MOCK_EMAILS[person];
  if (email === undefined) throw new Error(`no mock email for ${person}`);
  await page.getByLabel('Email').fill(email);
  await page.getByLabel('Password', { exact: true }).fill('mock-password-example');
  await page.getByRole('button', { name: 'Sign in', exact: true }).click();
}

/** The login form's submit button; absent once the page has moved on. */
export const signInButton = (page: Page) =>
  page.getByRole('button', { name: 'Sign in', exact: true });
