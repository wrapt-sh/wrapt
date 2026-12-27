import { expect, test } from '@playwright/test';
import { expectNoSeriousA11yViolations } from './support/a11y.ts';
import { MAYA_STATE } from './support/users.ts';

test.use({ storageState: MAYA_STATE });

test('@TSK-FR-01 @TSK-FR-02 @TSK-FR-13 @TSK-FR-33 @TSK-FR-35 @TSK-FR-40 @SHL-FR-10 @SHL-FR-24 create, attach, complete, filter and resolve a task', async ({
  page,
}) => {
  // Passing runs on CI's debug server binary take 14–29 s (median 24 s), at the default 30 s.
  test.setTimeout(90_000);
  const title = `Tasks journey ${Date.now().toString(36)}`;
  await page.goto('/tasks');
  const todo = page.getByRole('region', { name: 'To do', exact: true });
  await expect(todo).toBeVisible();

  await page.keyboard.press('c');
  const create = page.getByRole('dialog', { name: 'New task', exact: true });
  await create.getByRole('textbox', { name: 'Title', exact: true }).fill(title);
  await create.getByRole('button', { name: /^Type:/ }).click();
  await page.getByRole('option', { name: /^Development/ }).click();
  // No template and no Project pill; Status is carried from the board column.
  await expect(create.getByRole('button', { name: /^Project/ })).toHaveCount(0);
  await expect(create.getByRole('button', { name: 'Status: To do', exact: true })).toBeVisible();
  await create.getByRole('button', { name: 'Create task', exact: true }).click();
  await expect(create).toBeHidden();
  const card = todo.getByRole('link', { name: title, exact: true });
  await expect(card).toBeVisible();
  await expectNoSeriousA11yViolations(page);

  const key = (await card.getAttribute('href'))?.match(/\/tasks\/(T-\d+)$/)?.[1] ?? '';
  expect(key).toMatch(/^T-\d+$/);
  const board = page.locator('#task-board');
  // This marker is lost if opening or editing the drawer remounts the board.
  await board.evaluate((element) => {
    element.setAttribute('data-e2e-board', 'tasks-journey');
  });
  // The modal drawer hides the mounted board from the accessibility tree.
  const columnCard = (name: string) =>
    board
      .getByRole('region', { name, exact: true, includeHidden: true })
      .getByRole('link', { name: title, exact: true, includeHidden: true });
  await card.click();
  await expect(page).toHaveURL(
    (url) => url.pathname === '/default/tasks' && url.searchParams.get('peek') === key,
  );
  const drawer = page.getByRole('dialog', { name: title, exact: true });
  await expect(drawer).toBeVisible();
  await expect(drawer.getByRole('heading', { name: title, exact: true })).toBeVisible();
  await expect(board).toHaveAttribute('data-e2e-board', 'tasks-journey');
  await expect(columnCard('To do')).toBeVisible();
  const task = page.getByRole('region', { name: `Task ${key}`, exact: true });
  await expect(drawer.getByRole('region', { name: `Task ${key}`, exact: true })).toBeVisible();
  const status = task.getByRole('button', { name: /^Set status:/ });
  // The status glyph has an SVG title too; assert the rendered property text.
  await expect(status).toHaveText('To do', { useInnerText: true });
  let previous = 'To do';
  for (const next of ['In progress', 'In review', 'Done']) {
    await status.click();
    const picker = page.getByRole('dialog', { name: 'Status', exact: true });
    // The picker updates optimistically; wait for the server to accept each change before
    // checking board membership or navigating away.
    const saved = page.waitForResponse(
      (response) =>
        response.request().method() !== 'GET' &&
        new URL(response.url()).pathname.startsWith(`/api/v1/tasks/${key}`) &&
        response.ok(),
    );
    await picker.getByRole('option', { name: new RegExp(`^${next}`) }).click();
    await saved;
    await expect(picker).toBeHidden();
    await expect(status).toHaveText(next, { useInnerText: true });
    await expect(columnCard(next)).toBeVisible();
    await expect(columnCard(previous)).toHaveCount(0);
    await expect(board).toHaveAttribute('data-e2e-board', 'tasks-journey');
    await expect(page).toHaveURL(
      (url) => url.pathname === '/default/tasks' && url.searchParams.get('peek') === key,
    );
    previous = next;
  }

  await page.keyboard.press('Escape');
  await expect(page).toHaveURL(
    (url) => url.pathname === '/default/tasks' && !url.searchParams.has('peek'),
  );
  await expect(drawer).toHaveCount(0);
  await expect(board).toHaveAttribute('data-e2e-board', 'tasks-journey');
  await columnCard('Done').click();
  await expect(page).toHaveURL(
    (url) => url.pathname === '/default/tasks' && url.searchParams.get('peek') === key,
  );
  await expect(drawer).toBeVisible();
  const fullPage = drawer.getByRole('link', { name: 'Open full page', exact: true });
  await expect(fullPage).toHaveAttribute('href', `/default/tasks/${key}`);
  await fullPage.click();
  await expect(page).toHaveURL(
    (url) => url.pathname === `/default/tasks/${key}` && !url.searchParams.has('peek'),
  );
  await expect(drawer).toHaveCount(0);
  await expect(task.getByRole('heading', { name: title, exact: true })).toBeVisible();
  await expect(status).toHaveText('Done', { useInnerText: true });

  // The attachment must come from the task DTO again after a browser reload.
  await task.getByLabel('Attach files', { exact: true }).setInputFiles({
    name: 'journey-brief.txt',
    mimeType: 'text/plain',
    buffer: Buffer.from('A fictional launch brief.'),
  });
  await expect(
    task.getByRole('link', { name: 'Download journey-brief.txt', exact: true }),
  ).toBeVisible();
  await page.reload();
  await expect(
    task.getByRole('link', { name: 'Download journey-brief.txt', exact: true }),
  ).toBeVisible();
  await expect(task.getByText('journey-brief.txt', { exact: true })).toBeVisible();

  await page.goto('/tasks');
  const layout = page.getByRole('navigation', { name: 'Task layout', exact: true });
  await expect(layout.getByRole('button', { name: 'Board', exact: true })).toHaveAttribute(
    'aria-current',
    'page',
  );
  const list = layout.getByRole('button', { name: 'List', exact: true });
  await list.click();
  await expect(page).toHaveURL(
    (url) => url.pathname === '/default/tasks' && url.searchParams.get('view') === 'list',
  );
  await expect(list).toHaveAttribute('aria-current', 'page');
  // Created includes Maya's completed tasks as well as her open tasks.
  const view = page.getByRole('combobox', { name: 'View', exact: true });
  await expect(view).toHaveText('All tasks');
  await view.click();
  await page.getByRole('option', { name: 'Created', exact: true }).click();
  await expect(view).toHaveText('Created');
  await expect(page).toHaveURL(
    (url) =>
      url.searchParams.get('builtin') === 'my_created' && url.searchParams.get('view') === 'list',
  );
  await expect(list).toHaveAttribute('aria-current', 'page');
  const filter = page.getByRole('textbox', { name: 'Filter tasks', exact: true });
  await filter.fill('status:done');
  await expect(page).toHaveURL((url) => url.searchParams.get('q') === 'status:done');
  await expect(
    page
      .getByRole('group', { name: 'Active filters', exact: true })
      .getByRole('button', { name: 'Edit status:done', exact: true }),
  ).toBeVisible();
  const types = page.getByRole('group', { name: 'Task types', exact: true });
  const development = types.getByRole('button', { name: /^Development\b/ });
  await development.click();
  await expect(development).toHaveAttribute('aria-pressed', 'true');
  await expect(page).toHaveURL((url) => url.searchParams.get('type') === 'dev');
  await expect(
    page.getByRole('region', { name: 'Task list', exact: true }).getByRole('link', {
      name: title,
      exact: true,
    }),
  ).toBeVisible();

  await filter.fill('');
  await types.getByRole('button', { name: /^All\b/ }).click();
  await expect(page).toHaveURL(
    (url) => !url.searchParams.has('q') && !url.searchParams.has('type'),
  );
  await expect(filter).toHaveValue('');
  await expect(types.getByRole('button', { name: /^All\b/ })).toHaveAttribute(
    'aria-pressed',
    'true',
  );
  await expect(
    page.getByRole('group', { name: 'Active filters', exact: true, includeHidden: true }),
  ).toHaveCount(0);

  // Playwright's Desktop Chrome user agent is Linux, so the SPA binds Control+K on every host.
  await page.keyboard.press('Control+K');
  const palette = page.getByRole('combobox', { name: 'Search or run a command', exact: true });
  await expect(palette).toBeFocused();
  await palette.fill(key);
  // The exact-reference row ends with "<key> · task"; the search results add a non-active
  // "Open ... <key>" row that also ends with the key (SV1, ADR-0011).
  await expect(
    page.getByRole('option', { name: new RegExp(`(^|\\s)${key} · task$`) }),
  ).toHaveAttribute('aria-selected', 'true');
  await page.keyboard.press('Enter');
  await expect(page).toHaveURL((url) => url.pathname === `/default/tasks/${key}`);
  await expect(task.getByRole('heading', { name: title, exact: true })).toBeVisible();
  await expect(status).toHaveText('Done', { useInnerText: true });

  await page.goto(`/r/${key}`);
  await expect(page).toHaveURL((url) => url.pathname === `/default/tasks/${key}`);
  await expect(task.getByRole('heading', { name: title, exact: true })).toBeVisible();
  await expect(status).toHaveText('Done', { useInnerText: true });
  await expectNoSeriousA11yViolations(page);
});

test('@TSK-FR-33 the task context menu opens from the keyboard, is accessible and changes priority', async ({
  page,
}) => {
  test.setTimeout(90_000);
  await page.goto('/tasks');
  const card = page.getByRole('group', { name: /^T-\d+ / }).first();
  await expect(card).toBeVisible();
  await card.focus();
  await page.keyboard.press('Shift+F10');
  const menu = page.getByRole('menu').first();
  await expect(menu).toBeVisible();
  await expect(menu.getByRole('menuitem', { name: /^Status/ })).toBeVisible();
  await expect(menu.getByRole('menuitem', { name: /^Delete/ })).toBeVisible();
  await expectNoSeriousA11yViolations(page);
  await menu.getByRole('menuitem', { name: /^Priority/ }).click();
  await page.getByRole('combobox', { name: /Change priority to/ }).waitFor();
  await page.keyboard.press('2');
  await expect(page.getByRole('menu')).toHaveCount(0);
  // The same submenu with real pointer clicks: the unit tests dispatch click events directly.
  await card.focus();
  await page.keyboard.press('Shift+F10');
  await page.getByRole('menuitem', { name: /^Priority/ }).click();
  await page.getByRole('option', { name: /Low/ }).click();
  await expect(page.getByRole('menu')).toHaveCount(0);
});
