import { expect, test, type Download, type Locator, type Page } from '@playwright/test';
import { signInAs } from './mock-sign-in.ts';

/** The fictional retrospective board of the Boards mock (B-7), seeded with stickies. */
const RETRO = '/boards/B-7';
const stickies = '[data-bi][data-type="sticky"]';

async function ready(page: Page) {
  await page.evaluate(async () => {
    await document.fonts.ready;
  });
  await page.mouse.move(0, 0);
}

async function openBoard(page: Page, path = RETRO) {
  await page.goto(path);
  await expect(page.locator('[data-slot="board-canvas"]')).toBeVisible();
  await expect(page.locator(stickies).first()).toBeVisible();
  // The dot on Threads in the rail comes with its own request.
  await expect(page.getByLabel('Agent threads running', { exact: true })).toBeVisible();
  await ready(page);
}

/** The box of an element on screen; a failure when it is not shown. */
async function boxOf(locator: Locator) {
  const box = await locator.boundingBox();
  if (box === null) throw new Error('the element has no box on screen');
  return box;
}

/** Labels the seeded connector of the retro board, so the label chip is on screen. */
async function labelConnector(page: Page, label: string) {
  const line = page.locator('[data-slot="connector"] [data-type="connector"] .bc-line').first();
  await expect(line).toBeAttached();
  const box = await boxOf(line);
  await page.mouse.click(box.x + box.width / 2, box.y + box.height / 2);
  await page.keyboard.press('Enter');
  await page.getByRole('textbox', { name: 'Connector label', exact: true }).fill(label);
  await page.keyboard.press('Enter');
  await expect(page.locator('[data-slot="connector-label"]')).toContainText(label);
  await page.keyboard.press('Escape');
  // The edit is sent to the server; the header says "Saving…" until it is acknowledged.
  await expect(page.locator('[data-slot="save-indicator"]')).toHaveAttribute('data-state', 'saved');
}

/**
 * Waits until every person in the dialog is named, so a placeholder is never captured. The list
 * comes first: before it is there, nothing is loading either.
 */
async function namesResolved(scope: Locator) {
  await expect(scope.locator('[data-slot="share-member"]').first()).toBeVisible();
  await expect(scope.locator('[data-person-avatar="loading"]')).toHaveCount(0);
  await expect(scope.getByLabel('Loading name')).toHaveCount(0);
  await expect(scope).not.toContainText('this person');
}

/** Opens the export dialog of the open board from the board menu. */
async function openExportDialog(page: Page) {
  await page.getByRole('button', { name: 'Board menu', exact: true }).click();
  await page.getByRole('menuitem', { name: /^Export/ }).click();
  const dialog = page.getByRole('dialog', { name: 'Export board', exact: true });
  await expect(dialog).toBeVisible();
  return dialog;
}

/** The first bytes of a download, as text. */
async function headOf(download: Download, length: number) {
  const stream = await download.createReadStream();
  const chunks: Buffer[] = [];
  let size = 0;
  for await (const chunk of stream) {
    const part = Buffer.from(chunk as Uint8Array);
    chunks.push(part);
    size += part.length;
    if (size >= length) break;
  }
  return Buffer.concat(chunks).subarray(0, length).toString('latin1');
}

async function signIn(page: Page, path: string) {
  await page.goto(path);
  await signInAs(page, 'Maya Lind');
  await expect(page).toHaveURL(path);
}

for (const theme of ['light', 'dark'] as const) {
  test.describe(theme, () => {
    test.use({ colorScheme: theme });

    test.beforeEach(async ({ page }) => {
      await page.clock.setFixedTime(new Date('2026-10-20T10:00:00+02:00'));
      await page.addInitScript((value) => {
        localStorage.setItem('wrapt.theme', value);
      }, theme);
      await signIn(page, '/boards');
      await expect(page.locator('html')).toHaveAttribute('data-theme', theme);
    });

    test('list', async ({ page }) => {
      await expect(page.locator('[data-slot="board-card"]').first()).toBeVisible();
      await expect(page.getByText('Sprint 41 retro', { exact: true })).toBeVisible();
      const folders = page.getByRole('group', { name: 'Folders', exact: true });
      await expect(folders.getByRole('button', { name: /^Retros/ })).toBeVisible();
      await ready(page);
      await expect(page).toHaveScreenshot(`list-${theme}.png`, { fullPage: true });
    });

    test('move to folder menu', async ({ page }) => {
      await expect(page.getByRole('group', { name: 'Folders', exact: true })).toBeVisible();
      await page.getByRole('button', { name: 'Board menu: Checkout flow', exact: true }).click();
      const menu = page.getByRole('menu', { name: 'Move to folder', exact: true });
      await expect(menu).toBeVisible();
      await expect(menu.getByRole('menuitem', { name: 'No folder', exact: true })).toBeVisible();
      await ready(page);
      await expect(page).toHaveScreenshot(`move-to-folder-${theme}.png`);
    });

    test('folder chip menu', async ({ page }) => {
      await page.getByRole('button', { name: 'Folder menu: Retros', exact: true }).click();
      await expect(page.getByRole('menuitem', { name: 'Rename', exact: true })).toBeVisible();
      await ready(page);
      await expect(page).toHaveScreenshot(`folder-menu-${theme}.png`);
    });

    test('export dialog as PDF', async ({ page }) => {
      await openBoard(page);
      const dialog = await openExportDialog(page);
      await dialog.getByRole('button', { name: 'PDF', exact: true }).click();
      await expect(dialog.getByRole('button', { name: 'By frame', exact: true })).toBeVisible();
      await ready(page);
      await expect(page).toHaveScreenshot(`export-pdf-${theme}.png`);
    });

    // Follow banner and offline indicator are not captured: the browser mock has no second
    // person on the board (the `?as=` socket is a unit-test hook) and no way to cut the socket.

    test('picker', async ({ page }) => {
      await page.goto('/boards?new=1');
      const dialog = page.getByRole('dialog', { name: 'New board', exact: true });
      await expect(dialog).toBeVisible();
      await expect(
        dialog
          .getByRole('group', { name: 'Templates' })
          .getByRole('button', { name: /^Retrospective/ }),
      ).toBeVisible();
      await ready(page);
      await expect(page).toHaveScreenshot(`picker-${theme}.png`);
    });

    test('canvas', async ({ page }) => {
      await openBoard(page);
      await page.locator(stickies).filter({ hasText: 'Releases were calm' }).click();
      await expect(page.getByRole('toolbar', { name: 'Item style' })).toBeVisible();
      await ready(page);
      await expect(page).toHaveScreenshot(`canvas-${theme}.png`);
    });

    test('share', async ({ page }) => {
      await openBoard(page);
      await page.getByRole('button', { name: 'Share', exact: true }).click();
      const dialog = page.getByRole('dialog', { name: /^Share/ });
      await expect(dialog).toBeVisible();
      await namesResolved(dialog);
      await ready(page);
      await expect(page).toHaveScreenshot(`share-${theme}.png`);
    });

    test('connector with a label', async ({ page }) => {
      await openBoard(page);
      await labelConnector(page, 'Needs a rota');
      await ready(page);
      await expect(page).toHaveScreenshot(`connector-label-${theme}.png`);
    });

    test('frame panel', async ({ page }) => {
      await openBoard(page);
      const panel = page.locator('[data-slot="frame-panel"]');
      await expect(panel).toBeVisible();
      await expect(panel.getByText('Next steps', { exact: true })).toBeVisible();
      await ready(page);
      await expect(page).toHaveScreenshot(`frame-panel-${theme}.png`);
    });

    test('versions panel', async ({ page }) => {
      await openBoard(page);
      await page.getByRole('button', { name: 'Board menu', exact: true }).click();
      await page.getByRole('menuitem', { name: 'Version history', exact: true }).click();
      const panel = page.locator('[data-slot="versions-panel"]');
      await expect(panel).toBeVisible();
      await panel.getByRole('button', { name: 'Save version', exact: true }).click();
      const dialog = page.getByRole('dialog', { name: 'Save version', exact: true });
      await dialog.getByRole('textbox', { name: 'Name', exact: true }).fill('Before the review');
      await dialog.getByRole('button', { name: 'Save version', exact: true }).click();
      await expect(dialog).toBeHidden();
      await expect(
        panel.getByRole('list', { name: 'Versions' }).getByText('Before the review'),
      ).toBeVisible();
      await expect(panel.getByText('Loading versions…')).toHaveCount(0);
      await expect(panel.getByText('Maya Lind').first()).toBeVisible();
      await expect(panel.locator('[data-person-avatar="loading"]')).toHaveCount(0);
      await ready(page);
      await expect(page).toHaveScreenshot(`versions-${theme}.png`);
    });
  });
}

test.describe('journey', () => {
  test.beforeEach(async ({ page }) => {
    await page.addInitScript(() => {
      localStorage.setItem('wrapt.theme', 'light');
    });
    await signIn(page, '/tasks');
  });

  test('opens Boards from the module rail and creates a board from the picker', async ({
    page,
  }) => {
    await page.getByRole('link', { name: 'Boards', exact: true }).first().click();
    await expect(page).toHaveURL('/boards');
    await page.getByRole('button', { name: 'New board', exact: true }).click();
    const dialog = page.getByRole('dialog', { name: 'New board', exact: true });
    await dialog
      .getByRole('group', { name: 'Templates' })
      .getByRole('button', { name: /^Retrospective/ })
      .click();
    await dialog.getByRole('button', { name: 'Use Retrospective', exact: true }).click();
    await expect(page).toHaveURL(/\/boards\/B-\d+$/);
    await expect(page.locator('[data-slot="board-canvas"]')).toBeVisible();
    await expect(page.locator(stickies).first()).toBeVisible();
  });

  test('places, moves, edits and undoes a sticky; zoom, minimap, share, export', async ({
    page,
  }) => {
    await openBoard(page);
    const canvas = page.locator('[data-slot="board-canvas"]');
    const before = await page.locator(stickies).count();

    // Place a sticky with N on an empty spot.
    await page.keyboard.press('n');
    const box = await boxOf(canvas);
    await page.mouse.click(box.x + box.width - 160, box.y + box.height - 160);
    await expect(page.locator(stickies)).toHaveCount(before + 1);
    await page.keyboard.press('Escape');
    await page.keyboard.press('Escape');

    // Move it.
    const sticky = page.locator(stickies).last();
    const start = await boxOf(sticky);
    const cx = start.x + start.width / 2;
    const cy = start.y + start.height / 2;
    await page.mouse.move(cx, cy);
    await page.mouse.down();
    await page.mouse.move(cx - 120, cy - 80, { steps: 8 });
    await page.mouse.up();
    const moved = await boxOf(sticky);
    expect(Math.abs(moved.x - start.x)).toBeGreaterThan(40);

    // Edit its text.
    await page.keyboard.press('Enter');
    const editor = page.getByRole('textbox', { name: 'Item text' });
    await expect(editor).toBeVisible();
    await page.keyboard.type('Journey sticky');
    await page.keyboard.press('Escape');
    await expect(sticky).toContainText('Journey sticky');

    // Undo the text edit.
    await page.keyboard.press('ControlOrMeta+z');
    await expect(sticky).not.toContainText('Journey sticky');

    // Zoom with the keyboard and the zoom control.
    const level = page.getByRole('button', { name: 'Zoom level', exact: true });
    await page.keyboard.press('0');
    await expect(level).toHaveText('100%');
    await page.keyboard.press('-');
    await expect(level).not.toHaveText('100%');
    await page.getByRole('button', { name: 'Zoom in', exact: true }).click();
    await page.getByRole('button', { name: 'Zoom to fit', exact: true }).click();

    // The minimap toggles.
    const minimap = page.getByRole('group', { name: 'Minimap' });
    const shown = await minimap.isVisible();
    await page.getByRole('button', { name: 'Toggle minimap', exact: true }).click();
    await expect(minimap).toBeVisible({ visible: !shown });

    // Share opens.
    await page.getByRole('button', { name: 'Share', exact: true }).click();
    const share = page.getByRole('dialog', { name: /^Share/ });
    await expect(share).toBeVisible();
    await page.keyboard.press('Escape');
    await expect(share).toBeHidden();

    // Export as PNG downloads a file.
    await page.getByRole('button', { name: 'Board menu', exact: true }).click();
    await page.getByRole('menuitem', { name: /^Export/ }).click();
    const dialog = page.getByRole('dialog', { name: 'Export board', exact: true });
    const download = page.waitForEvent('download');
    await dialog.getByRole('button', { name: 'Download', exact: true }).click();
    expect((await download).suggestedFilename()).toMatch(/\.png$/);
  });

  test('labels a connector, then shows the frame panel and saves and restores a version', async ({
    page,
  }) => {
    await openBoard(page);

    // Label the seeded connector; the chip shows the text.
    await labelConnector(page, 'Needs a rota');

    // The frames panel lists the seeded frame; the board bar button toggles it.
    const panel = page.locator('[data-slot="frame-panel"]');
    await expect(panel.getByText('Next steps', { exact: true })).toBeVisible();
    const toggle = page.getByRole('button', { name: 'Frames panel', exact: true });
    await toggle.click();
    await expect(panel).toBeHidden();
    await toggle.click();
    await expect(panel).toBeVisible();

    // Save a version, then restore it; the safety version is saved first.
    await page.getByRole('button', { name: 'Board menu', exact: true }).click();
    await page.getByRole('menuitem', { name: 'Version history', exact: true }).click();
    const versions = page.locator('[data-slot="versions-panel"]');
    await versions.getByRole('button', { name: 'Save version', exact: true }).click();
    const save = page.getByRole('dialog', { name: 'Save version', exact: true });
    await save.getByRole('textbox', { name: 'Name', exact: true }).fill('Journey version');
    await save.getByRole('button', { name: 'Save version', exact: true }).click();
    const list = versions.getByRole('list', { name: 'Versions' });
    await expect(list.getByText('Journey version')).toBeVisible();
    await list.getByText('Journey version').click();
    await list.getByRole('button', { name: 'Restore', exact: true }).click();
    const restore = page.getByRole('dialog', { name: /^Restore/ });
    await restore.getByRole('button', { name: 'Restore', exact: true }).click();
    await expect(restore).toBeHidden();
    await expect(list.getByText('Before restore').first()).toBeVisible();
  });

  test('creates a folder and moves a board into it', async ({ page }) => {
    await page.goto('/boards');
    const bar = page.getByRole('group', { name: 'Folders', exact: true });
    await bar.getByRole('button', { name: 'New folder', exact: true }).click();
    const dialog = page.getByRole('dialog', { name: 'New folder', exact: true });
    await dialog.getByRole('textbox', { name: 'Name', exact: true }).fill('Customers');
    await dialog.getByRole('button', { name: 'Create folder', exact: true }).click();
    await expect(dialog).toBeHidden();
    await expect(bar.getByRole('button', { name: 'Customers 0', exact: true })).toHaveAttribute(
      'aria-pressed',
      'true',
    );

    await bar.getByRole('button', { name: /^All boards/ }).click();
    await page.getByRole('button', { name: 'Board menu: Checkout flow', exact: true }).click();
    const menu = page.getByRole('menu', { name: 'Move to folder', exact: true });
    await menu.getByRole('menuitem', { name: 'Customers', exact: true }).click();
    await expect(bar.getByRole('button', { name: 'Customers 1', exact: true })).toBeVisible();

    await bar.getByRole('button', { name: 'Customers 1', exact: true }).click();
    await expect(page.getByText('Checkout flow', { exact: true })).toBeVisible();
    await expect(page.getByText('Sprint 41 retro', { exact: true })).toHaveCount(0);
  });

  test('exports the board as a PDF', async ({ page }) => {
    await openBoard(page);
    const dialog = await openExportDialog(page);
    await dialog.getByRole('button', { name: 'PDF', exact: true }).click();
    await dialog.getByRole('button', { name: 'Whole board', exact: true }).click();
    const download = page.waitForEvent('download');
    await dialog.getByRole('button', { name: 'Download', exact: true }).click();
    const file = await download;
    expect(file.suggestedFilename()).toMatch(/\.pdf$/);
    expect(await headOf(file, 4)).toBe('%PDF');
  });
});
