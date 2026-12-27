import { expect, test } from '@playwright/test';
import { expectNoSeriousA11yViolations } from './support/a11y.ts';
import { serveScriptedProvider } from './support/ai.ts';
import { MAYA_STATE } from './support/users.ts';

/*
 * Ask from anywhere (HL7 and E14; PRD-00 SHL-FR-147,
 * SHL-FR-16): ⌘J (Ctrl+J here) over a task's peek opens the Ask overlay with the task as its pill;
 * the question carries it as `context` to the server's real Ask loop, whose `ai` double
 * (`support/ai.ts`) reads it through the real gateway, and the answer cites it in place. Esc closes
 * the overlay and leaves the peek open; ⌘K's last row asks the palette's query in the overlay,
 * which lists the question just asked.
 */
test.use({ storageState: MAYA_STATE });

test('@SHL-FR-147 @SHL-FR-16 ⌘J over a peek asks about its task, and the ⌘K row asks too', async ({
  page,
}) => {
  test.setTimeout(90_000);
  const provider = await serveScriptedProvider(
    'T-3',
    (ref) => `This checklist is tracked in [[${ref}]].`,
  );
  try {
    await page.goto('/tasks?peek=T-3');
    const peek = page.locator('[data-slot="drawer-content"]');
    await expect(peek.getByRole('heading').first()).toBeVisible();

    await page.keyboard.press('ControlOrMeta+j');
    const dialog = page.getByRole('dialog', { name: 'Ask' });
    const input = dialog.getByRole('textbox', { name: 'Ask a question' });
    await expect(input).toBeFocused();
    // The peek's task is the pill, titled as it resolves for her.
    await expect(dialog.getByRole('button', { name: 'Remove T-3' })).toBeVisible();

    await input.fill('Where is this tracked?');
    const created = page.waitForResponse(
      (r) => r.request().method() === 'POST' && new URL(r.url()).pathname === '/api/v1/asks',
    );
    await dialog.getByRole('button', { name: 'Send', exact: true }).click();
    const response = await created;
    expect(response.status(), await response.text()).toBe(202);
    expect(response.request().postDataJSON()).toEqual({
      question: 'Where is this tracked?',
      context: ['T-3'],
      project: 'default',
    });

    // The answer arrives in place; the citation is a chip, also in Sources.
    const answer = dialog.getByRole('region', { name: 'Answer' });
    await expect(answer.getByText(/is tracked in/)).toBeVisible({ timeout: 60_000 });
    await expect(answer.locator('[data-ref="T-3"]')).toHaveCount(2);
    await expect(input).toBeFocused();
    expect(provider.requests).toHaveLength(2);
    await expectNoSeriousA11yViolations(page);

    // Esc closes Ask alone: the peek stays.
    await page.keyboard.press('Escape');
    await expect(dialog).toHaveCount(0);
    await expect(peek).toBeVisible();
    await expect(page).toHaveURL((url) => url.searchParams.get('peek') === 'T-3');

    // ⌘K: "Ask: …" is the last row, after "Search for …", and opens the overlay with the query.
    await page.keyboard.press('ControlOrMeta+k');
    const palette = page.getByRole('dialog', { name: 'Command palette' });
    await palette
      .getByRole('combobox', { name: 'Search or run a command' })
      .fill('harbor checklist owner');
    const row = palette.getByRole('option', { name: /Ask: harbor checklist owner/ });
    await expect(row).toBeVisible();
    await expect(palette.getByRole('option').last()).toHaveText(/Ask: harbor checklist owner/);
    await row.click();
    await expect(palette).toHaveCount(0);
    await expect(input).toHaveValue('harbor checklist owner');
    // The question asked above is the first of her recent questions.
    await expect(
      dialog.getByRole('region', { name: 'Recent questions' }).getByRole('button').first(),
    ).toContainText('Where is this tracked?');
  } finally {
    await provider.close();
  }
});
