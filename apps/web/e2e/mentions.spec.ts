import { expect, test } from '@playwright/test';
import { expectNoSeriousA11yViolations } from './support/a11y.ts';
import { MAYA_STATE, TOM_STATE } from './support/users.ts';

test('@SHL-FR-26 @SHL-FR-31 @SHL-FR-32 mentions Maya by keyboard and shows Tom’s name in comments and her Inbox', async ({
  browser,
}) => {
  test.setTimeout(60_000);
  // Global setup creates these sessions through identity's development sign-in.
  const tomContext = await browser.newContext({ storageState: TOM_STATE });
  const mayaContext = await browser.newContext({ storageState: MAYA_STATE });
  try {
    const tom = await tomContext.newPage();
    await tom.goto('/tasks/T-1');
    await tom.getByRole('button', { name: /^Comment/ }).click();
    const composer = tom
      .getByRole('group', { name: 'Comment', exact: true })
      .locator('[contenteditable="true"]');
    await expect(composer).toBeFocused();
    const prefix = `People journey ${Date.now().toString(36)} `;
    await composer.pressSequentially(`${prefix}@ma`);
    const people = tom.getByRole('listbox', { name: 'People' });
    const mayaOption = people.getByRole('option', { name: /Maya Lind @maya/ });
    await expect(mayaOption).toBeVisible();
    await expectNoSeriousA11yViolations(tom);
    // The directory's first match is keyboard-active as soon as suggestions arrive.
    await expect(mayaOption).toHaveAttribute('aria-selected', 'true');
    await composer.press('Enter');
    await expect(composer).toContainText(prefix.trim());
    await expect(composer.locator('[data-type="mention"][data-handle="maya"]')).toBeVisible();
    await expect(people).not.toBeVisible();
    const posted = tom.waitForResponse(
      (response) =>
        new URL(response.url()).pathname === '/api/v1/comments' &&
        response.request().method() === 'POST' &&
        response.status() === 201,
    );
    await composer.press('ControlOrMeta+Enter');
    const comment = (await (await posted).json()) as { id: string };
    const article = tom.locator(`article[data-comment-id="${comment.id}"]`);
    await expect(article.locator('header').getByText('Tom Becker', { exact: true })).toBeVisible();
    await expect(article.getByText('@Maya Lind', { exact: true })).toBeVisible();
    await expect(tom.getByRole('button', { name: 'Submit', exact: true })).toBeDisabled();

    const maya = await mayaContext.newPage();
    // Tie the assertion to this comment even when the seeded database has older mentions.
    let itemId: string | undefined;
    await expect(async () => {
      const response = await maya.request.get('/api/v1/inbox/items?tab=mentions');
      expect(response.ok()).toBe(true);
      const page = (await response.json()) as {
        items: { id: string; source_ref: string | null }[];
      };
      itemId = page.items.find((item) => item.source_ref === `comment:${comment.id}`)?.id;
      expect(itemId).toBeDefined();
    }).toPass({ timeout: 10_000 });
    await maya.goto('/inbox/mentions');
    const mention = maya
      .getByRole('grid', { name: 'Inbox items' })
      .locator(`[data-item-id="${itemId ?? ''}"]`);
    await expect(
      mention.getByText('You were mentioned in a comment on T-1', { exact: true }),
    ).toBeVisible();
    await expect(mention.getByText('Tom Becker', { exact: true })).toBeVisible();
    await expectNoSeriousA11yViolations(maya);
  } finally {
    await tomContext.close();
    await mayaContext.close();
  }
});
