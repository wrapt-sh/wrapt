import { expect, type Page } from '@playwright/test';

/**
 * Waits for the live dot on Threads in the navigation. It comes from a lazy slot plus a counts
 * request, so it can land after the rest of the screen, and the seed always has a running thread:
 * every picture that shows the navigation shows the dot. By attribute, not by role: an open dialog
 * or drawer hides the navigation behind it from the accessibility tree.
 */
export async function liveDot(page: Page): Promise<void> {
  await expect(
    page.locator('[aria-label="Agent threads running"]').filter({ visible: true }).first(),
  ).toBeVisible();
}
