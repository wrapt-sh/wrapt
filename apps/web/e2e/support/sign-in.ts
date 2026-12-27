import type { Page } from '@playwright/test';

/**
 * Fills the login form as a person does: the Email and Password fields, then the button. The
 * server-rendered login page has a second Email field in its "Forgot your password?" form, so the
 * fields are looked up inside the form that holds the "Sign in" button.
 */
export async function submitSignInForm(
  page: Page,
  user: { email: string; password: string },
): Promise<void> {
  const form = page.locator('form', {
    has: page.getByRole('button', { name: 'Sign in', exact: true }),
  });
  await form.getByLabel('Email').fill(user.email);
  await form.getByLabel('Password', { exact: true }).fill(user.password);
  await form.getByRole('button', { name: 'Sign in', exact: true }).click();
}

/**
 * Answers the step-up page of a password session ("Sign in again"): it asks for the password only
 * and confirms with the "Confirm" button.
 */
export async function confirmWithPassword(page: Page, user: { password: string }): Promise<void> {
  await page.getByLabel('Password', { exact: true }).fill(user.password);
  await page.getByRole('button', { name: 'Confirm', exact: true }).click();
}
