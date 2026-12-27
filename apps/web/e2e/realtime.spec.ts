import { expect, test } from '@playwright/test';
import { expectNoSeriousA11yViolations } from './support/a11y.ts';
import { MAYA_STATE, TOM_STATE } from './support/users.ts';

// ADR-0025 journey 4 (second-context check) on a task. The 1 s of the ADR is the
// performance target; the gate allows 5 s for CI noise.
test('@PRD-00-6.6 @ADR-0005 a rename by Maya shows on Tom’s open pages without a reload', async ({
  browser,
}) => {
  // Six page loads in three contexts on CI's debug server binary: on a slow runner the default
  // 30 s budget ran out before the live checks (same as tasks-live.spec.ts).
  test.setTimeout(90_000);
  const stamp = Date.now().toString(36);
  const original = `Realtime journey ${stamp}`;
  const renamed = `Renamed in realtime ${stamp}`;

  const mayaContext = await browser.newContext({ storageState: MAYA_STATE });
  const tomContext = await browser.newContext({ storageState: TOM_STATE });
  try {
    // Maya creates her own task, so the journey does not depend on the other journeys.
    const maya = await mayaContext.newPage();
    await maya.goto('/tasks');
    await expect(maya.getByRole('region', { name: 'To do', exact: true })).toBeVisible();
    await maya.keyboard.press('c');
    const create = maya.getByRole('dialog', { name: 'New task', exact: true });
    await create.getByRole('textbox', { name: 'Title', exact: true }).fill(original);
    await create.getByRole('button', { name: /^Type:/ }).click();
    await maya.getByRole('option', { name: /^Development/ }).click();
    await create.getByRole('button', { name: 'Create task', exact: true }).click();
    await expect(create).toBeHidden();
    const card = maya
      .getByRole('region', { name: 'To do', exact: true })
      .getByRole('link', { name: original, exact: true });
    await expect(card).toBeVisible();
    const key = (await card.getAttribute('href'))?.match(/\/tasks\/(T-\d+)$/)?.[1] ?? '';
    expect(key).toMatch(/^T-\d+$/);

    await maya.goto(`/tasks/${key}`);
    const mayaTask = maya.getByRole('region', { name: `Task ${key}`, exact: true });
    await expect(mayaTask.getByRole('heading', { name: original, exact: true })).toBeVisible();

    // Tom has the task open, and the board open in a third page.
    const tom = await tomContext.newPage();
    await tom.goto(`/tasks/${key}`);
    const tomTask = tom.getByRole('region', { name: `Task ${key}`, exact: true });
    await expect(tomTask.getByRole('heading', { name: original, exact: true })).toBeVisible();
    const tomBoard = await tomContext.newPage();
    await tomBoard.goto('/tasks');
    const todo = tomBoard.getByRole('region', { name: 'To do', exact: true });
    await expect(todo.getByRole('link', { name: original, exact: true })).toBeVisible();

    // A navigation after this point would hide a missing live update.
    await tom.evaluate(() => {
      (window as unknown as { __noReload: boolean }).__noReload = true;
    });

    await mayaTask.getByRole('button', { name: original, exact: true }).click();
    await mayaTask.getByRole('textbox', { name: 'Title', exact: true }).fill(renamed);
    await maya.keyboard.press('Enter');
    await expect(mayaTask.getByRole('heading', { name: renamed, exact: true })).toBeVisible();

    await expect(tomTask.getByRole('heading', { name: renamed, exact: true })).toBeVisible({
      timeout: 5_000,
    });
    await expect(todo.getByRole('link', { name: renamed, exact: true })).toBeVisible({
      timeout: 5_000,
    });
    await expect(todo.getByRole('link', { name: original, exact: true })).toHaveCount(0);
    expect(
      await tom.evaluate(() => (window as unknown as { __noReload?: boolean }).__noReload),
    ).toBe(true);

    await expectNoSeriousA11yViolations(tom);
  } finally {
    await mayaContext.close();
    await tomContext.close();
  }
});
