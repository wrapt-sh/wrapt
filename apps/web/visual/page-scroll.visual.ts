import { expect, test, type Locator, type Page } from '@playwright/test';
import { signInAs } from './mock-sign-in.ts';

/*
 * Screens that fill the window scroll inside their own panes; the page itself does not scroll.
 * Their frames filled the viewport below their top but not above the inset panel's bottom margin
 * and border, so each page scrolled by 9 px (the owner's report of 2026-12-19; Threads has the same
 * assertion in threads-runner.visual.ts). No captures here.
 */
const screens: { name: string; path: string; pane: (page: Page) => Locator }[] = [
  {
    name: 'notes',
    path: '/notes/N-1',
    pane: (page) => page.getByRole('navigation', { name: 'Notes', exact: true }),
  },
  {
    name: 'loops',
    path: '/loops/L-1',
    pane: (page) => page.getByRole('navigation', { name: 'Loops', exact: true }),
  },
  {
    name: 'a/b tests',
    path: '/ab/AB-14',
    pane: (page) => page.getByRole('navigation', { name: 'A/B test list', exact: true }),
  },
  {
    name: 'a/b flags',
    path: '/ab/flags/FF-5',
    pane: (page) => page.getByRole('navigation', { name: 'Flag list', exact: true }),
  },
  {
    name: 'meetings',
    path: '/meetings/M-41',
    pane: (page) => page.getByRole('region', { name: 'Calls', exact: true }),
  },
  {
    name: 'board',
    path: '/boards/B-7',
    pane: (page) => page.locator('[data-slot="board-canvas"]'),
  },
  {
    name: 'task list',
    path: '/tasks?view=list',
    pane: (page) => page.getByRole('grid', { name: 'Tasks', exact: true }),
  },
];

for (const { name, path, pane } of screens) {
  test(`${name}: fills the panel and the page does not scroll`, async ({ page }) => {
    await page.clock.setFixedTime(new Date('2026-10-20T10:00:00+02:00'));
    await page.goto(path);
    await signInAs(page, 'Maya Lind');
    await expect(pane(page)).toBeVisible();
    const inner = await page.locator('main').evaluate((main) => {
      const style = getComputedStyle(main);
      return innerHeight - parseFloat(style.marginBottom) - parseFloat(style.borderBottomWidth);
    });
    expect(inner).toBe(891);
    await expect
      .poll(() =>
        pane(page).evaluate((el) => [
          document.documentElement.scrollHeight - innerHeight,
          Math.round(el.getBoundingClientRect().bottom),
        ]),
      )
      .toEqual([0, inner]);
  });
}
