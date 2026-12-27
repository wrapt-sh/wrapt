import { expect, test } from '@playwright/test';
import { MAYA_STATE, TOM_STATE } from './support/users.ts';

// ADR-0025 journey 4 and ADR-0031 membership correction, against the seeded backend.
test('@TSK-FR-17 @TSK-FR-37 @ADR-0025 @ADR-0031 live status, board/list membership and access revocation', async ({
  browser,
}) => {
  // Nine page loads in three contexts on CI's debug server binary: passing runs take 15–30 s
  // (median 26 s), so the default 30 s budget ran out at the visibility step now and then.
  test.setTimeout(90_000);
  const title = `Live tasks journey ${Date.now().toString(36)}`;
  const mayaContext = await browser.newContext({ storageState: MAYA_STATE });
  const tomContext = await browser.newContext({ storageState: TOM_STATE });
  try {
    const maya = await mayaContext.newPage();
    await maya.goto('/tasks');
    await expect(maya.getByRole('region', { name: 'To do', exact: true })).toBeVisible();
    await maya.keyboard.press('c');
    const create = maya.getByRole('dialog', { name: 'New task', exact: true });
    await create.getByRole('textbox', { name: 'Title', exact: true }).fill(title);
    await create.getByRole('button', { name: /^Type:/ }).click();
    await maya.getByRole('option', { name: /^Development/ }).click();
    await create.getByRole('button', { name: 'Create task', exact: true }).click();
    await expect(create).toBeHidden();
    const card = maya
      .getByRole('region', { name: 'To do', exact: true })
      .getByRole('link', { name: title, exact: true });
    await expect(card).toBeVisible();
    const key = (await card.getAttribute('href'))?.match(/\/tasks\/(T-\d+)$/)?.[1] ?? '';
    expect(key).toMatch(/^T-\d+$/);

    await maya.goto(`/tasks?peek=${key}`);
    const peek = maya.getByRole('dialog').filter({
      has: maya.getByRole('link', { name: 'Open full page', exact: true }),
    });
    const mayaTask = peek.getByRole('region', { name: `Task ${key}`, exact: true });
    const mayaStatus = mayaTask.getByRole('button', { name: /^Set status:/ });
    await expect(mayaStatus).toHaveText('To do', { useInnerText: true });

    const tom = await tomContext.newPage();
    await tom.goto(`/tasks/${key}`);
    const tomTask = tom.getByRole('region', { name: `Task ${key}`, exact: true });
    await expect(tomTask.getByRole('heading', { name: title, exact: true })).toBeVisible();
    const tomStatus = tomTask.getByRole('button', { name: /^Set status:/ });
    await expect(tomStatus).toHaveText('To do', { useInnerText: true });
    // This document marker survives client-side updates but disappears on a reload.
    await tom.evaluate(() => {
      document.documentElement.setAttribute('data-live-journey', 'tom-task');
    });

    await mayaStatus.click();
    const picker = maya.getByRole('dialog', { name: 'Status', exact: true });
    const inProgress = picker.getByRole('option', { name: /^In progress/ });
    await expect(inProgress).toBeEnabled();
    await inProgress.click();
    await expect(tomStatus).toHaveText('In progress', { useInnerText: true });
    await expect(mayaStatus).toHaveText('In progress', { useInnerText: true });

    const tomBoard = await tomContext.newPage();
    await tomBoard.goto('/tasks');
    const oldColumn = tomBoard.getByRole('region', { name: 'In progress', exact: true });
    const newColumn = tomBoard.getByRole('region', { name: 'In review', exact: true });
    await expect(oldColumn.getByRole('link', { name: title, exact: true })).toBeVisible();

    const tomList = await tomContext.newPage();
    await tomList.goto('/tasks?view=list');
    await tomList
      .getByRole('textbox', { name: 'Filter tasks', exact: true })
      .fill('status:in_progress');
    await expect(tomList).toHaveURL((url) => url.searchParams.get('q') === 'status:in_progress');
    const oldRow = tomList.getByRole('row').filter({
      has: tomList.getByRole('link', { name: title, exact: true }),
    });
    await expect(oldRow).toBeVisible();
    // Membership must change on these already-open documents too.
    for (const [page, marker] of [
      [tomBoard, 'tom-board'],
      [tomList, 'tom-list'],
    ] as const) {
      await page.evaluate((value) => {
        document.documentElement.setAttribute('data-live-journey', value);
      }, marker);
    }

    await mayaStatus.click();
    const inReview = picker.getByRole('option', { name: /^In review/ });
    await expect(inReview).toBeEnabled();
    await inReview.click();
    await Promise.all([
      (async () => {
        await expect(newColumn.getByRole('link', { name: title, exact: true })).toBeVisible();
        await expect(oldColumn.getByRole('link', { name: title, exact: true })).toHaveCount(0);
      })(),
      expect(oldRow).toHaveCount(0),
    ]);
    await expect(tomStatus).toHaveText('In review', { useInnerText: true });

    await mayaTask.getByRole('button', { name: 'Set visibility: Org', exact: true }).click();
    await expect(
      mayaTask.getByRole('button', { name: 'Set visibility: Restricted', exact: true }),
    ).toBeVisible();
    await expect(tom.getByRole('heading', { name: 'Not found', exact: true })).toBeVisible();
    await expect(tomTask).toHaveCount(0);
    await expect(tom.getByRole('heading', { name: title, exact: true })).toHaveCount(0);
    await expect(tom).toHaveURL((url) => url.pathname === `/default/tasks/${key}`);
    for (const [page, marker] of [
      [tom, 'tom-task'],
      [tomBoard, 'tom-board'],
      [tomList, 'tom-list'],
    ] as const) {
      await expect(page.locator('html')).toHaveAttribute('data-live-journey', marker);
    }
  } finally {
    await Promise.all([mayaContext.close(), tomContext.close()]);
  }
});
