import { expect, test, type Locator, type Page } from '@playwright/test';
import { liveDot } from './live-dot.ts';
import { signInAs, signInButton } from './mock-sign-in.ts';

/*
 * The Notes sidebar, the Library (NTS-FR-06 to NTS-FR-08) and sharing one page (NTS-FR-91), light
 * and dark. The viewport at
 * 1440x900, as rule 6 compares it with the mockup (`#notes`, `#notes/library`); beside an open page
 * only the sidebar. Maya's recent pages come from `wrapt.mock.notesDay`; dates, theme and fonts are
 * fixed, so nothing is masked.
 */
for (const theme of ['light', 'dark'] as const) {
  test.describe(theme, () => {
    test.use({ colorScheme: theme });

    async function openAt(page: Page, path: string, person = 'Maya Lind') {
      await page.clock.setFixedTime(new Date('2026-10-20T10:00:00+02:00'));
      await page.addInitScript((value) => {
        localStorage.setItem('wrapt.theme', value);
        localStorage.setItem('wrapt.mock.notesDay', '1');
      }, theme);
      await page.goto(path);
      await signInAs(page, person);
      await expect(signInButton(page)).toHaveCount(0);
      await expect(page.getByRole('navigation', { name: 'Notes', exact: true })).toBeVisible();
    }

    async function shot(page: Page, name: string, what: Page | Locator = page) {
      await expect(page.getByText('Loading…', { exact: true })).toHaveCount(0);
      await expect(page.getByText('Loading pages…', { exact: true })).toHaveCount(0);
      // The count of the view bar waits for every tree of the sidebar.
      await expect(page.getByText(/^\d+ pages? · agents read/)).toBeVisible();
      await page.evaluate(async () => {
        await document.fonts.ready;
      });
      if (what === page) await liveDot(page);
      await page.mouse.move(0, 0);
      await expect(what).toHaveScreenshot(`${name}-${theme}.png`);
    }

    const library = (page: Page, name: string) => page.getByRole('table', { name, exact: true });

    test('the sidebar beside a page', async ({ page }) => {
      await openAt(page, '/notes/N-14');
      await expect(page.getByRole('textbox', { name: 'Page title' })).toBeVisible();
      await expect(page.getByText('Accounts belong to the pool.', { exact: false })).toBeVisible();
      await expect(page.getByRole('region', { name: 'Recents' }).getByRole('link')).toHaveCount(6);
      // The sidebar alone: the page's text is drawn a little differently while its editor loads.
      await shot(page, 'sidebar', page.getByRole('navigation', { name: 'Notes', exact: true }));
    });

    test('library: teamspaces', async ({ page }) => {
      await openAt(page, '/notes/library');
      const table = library(page, 'Teamspaces');
      await table.getByRole('button', { name: 'Pages of Product', exact: true }).click();
      await table.getByRole('button', { name: 'Pages of Product handbook', exact: true }).click();
      await expect(table.getByRole('link', { name: 'Roadmap' })).toBeVisible();
      await page.getByRole('heading', { name: 'Library' }).click();
      await shot(page, 'library-teamspaces');
    });

    test('library: recents', async ({ page }) => {
      await openAt(page, '/notes/library?tab=recents');
      await expect(library(page, 'Recent pages').getByRole('link')).toHaveCount(8);
      await shot(page, 'library-recents');
    });

    test('library: private', async ({ page }) => {
      await openAt(page, '/notes/library?tab=private');
      await expect(library(page, 'Private pages').getByRole('link')).toHaveCount(1);
      await shot(page, 'library-private');
    });

    test('library: shared', async ({ page }) => {
      await openAt(page, '/notes/library?tab=shared');
      const table = library(page, 'Shared pages');
      await table
        .getByRole('button', { name: 'Pages of Runner cost estimates', exact: true })
        .click();
      await expect(table.getByRole('link')).toHaveCount(4);
      await page.getByRole('heading', { name: 'Library' }).click();
      await shot(page, 'library-shared');
    });

    // Her own private page; a page of a teamspace she is not in; a page of one she manages. The
    // dialog alone: the page behind it is drawn a little differently while its editor loads.
    for (const [name, key, access, people] of [
      ['share-private', 'N-16', 'Shared with 2', [/Maya Lind/, /Ines Moreau/, /Tom Becker/]],
      ['share-viewer', 'N-21', 'Shared with you', [/Members/, /Maya Lind/, /Ines Moreau/]],
      ['share-teamspace', 'N-12', 'Restricted', [/Members of Leadership/]],
    ] as const) {
      test(name, async ({ page }) => {
        await openAt(page, `/notes/${key}`);
        await page.getByRole('button', { name: access, exact: true }).click();
        const dialog = page.getByRole('dialog');
        // The names and the person picker come after the dialog.
        await expect(
          dialog.getByRole('list', { name: 'People with access' }).getByRole('listitem'),
        ).toHaveText([...people]);
        await expect(dialog.getByRole('combobox', { name: 'Person' })).toHaveCount(
          name === 'share-viewer' ? 0 : 1,
        );
        await shot(page, name, dialog);
      });
    }

    test('library: search', async ({ page }) => {
      await openAt(page, '/notes/library');
      await page.getByRole('searchbox', { name: 'Search teamspaces' }).fill('pr');
      const table = library(page, 'Teamspaces');
      await expect(table.getByRole('link', { name: 'Pricing page copy' })).toBeVisible();
      await page.getByRole('heading', { name: 'Library' }).click();
      await shot(page, 'library-search');
    });

    test('empty project', async ({ page }) => {
      await page.addInitScript(() => {
        localStorage.setItem('wrapt.mock.notesEmpty', '1');
      });
      await openAt(page, '/notes/library');
      await expect(page.getByText('No teamspaces yet.')).toBeVisible();
      await expect(page.getByText('Pages you open show up here.')).toBeVisible();
      await expect(page.getByText(/^0 pages · agents read/)).toBeVisible();
      await shot(page, 'empty-project');
    });
  });
}
