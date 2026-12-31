import { expect, test, type Page } from '@playwright/test';
import { liveDot } from './live-dot.ts';
import { loaded } from './loaded.ts';
import { signInAs } from './mock-sign-in.ts';

/** Waits for the screen's own content, no loading indicator, and the fonts; then parks the pointer. */
// The container emulates amd64 on an arm Mac; the first screens load slowly.
const patient = expect.configure({ timeout: 30_000 });

async function settled(page: Page, ready: (page: Page) => Promise<void>) {
  await ready(page);
  await liveDot(page);
  await expect(page.locator('[role="status"][aria-label^="Loading"]')).toHaveCount(0);
  await expect(page.getByRole('status').filter({ hasText: /^Loading$/ })).toHaveCount(0);
  await loaded(page);
  await page.evaluate(async () => {
    await document.fonts.ready;
  });
  await page.mouse.move(0, 0);
}

const cases: {
  name: string;
  url: string;
  ready: (page: Page) => Promise<void>;
}[] = [
  {
    name: 'metrics',
    url: '/product',
    ready: async (page) => {
      await patient(page.getByRole('group', { name: 'Metrics on this dashboard' })).toBeVisible();
      await patient(page.getByRole('list', { name: 'Annotations' })).toBeVisible();
      await patient(page.getByRole('button', { name: /^Annotation \d/ })).toHaveCount(4);
    },
  },
  {
    name: 'funnels',
    url: '/product/funnels',
    ready: async (page) => {
      await patient(
        page.getByRole('region', { name: 'Activation funnel, last 30 days' }),
      ).toBeVisible();
      await patient(page.getByRole('region', { name: 'Steps' })).toBeVisible();
    },
  },
  {
    name: 'retention',
    url: '/product/retention',
    ready: async (page) => {
      await patient(page.getByRole('table')).toBeVisible();
      await patient(page.getByRole('list', { name: 'Annotations' })).toBeVisible();
    },
  },
  {
    name: 'workspaces',
    url: '/product/workspaces',
    ready: async (page) => {
      await patient(page.getByRole('region', { name: 'Workspaces' })).toBeVisible();
      await patient(page.getByRole('row')).toHaveCount(7);
      await patient(page.getByRole('list', { name: 'Events' }).getByRole('listitem')).toHaveCount(
        12,
      );
    },
  },
  {
    name: 'workspace-drawer',
    url: '/product/workspaces?account=acme/pinecrest',
    ready: async (page) => {
      const drawer = page.getByRole('dialog', { name: 'pinecrest' });
      await patient(drawer.getByRole('group', { name: 'Weekly active users' })).toBeVisible();
      await patient(
        drawer.getByRole('region', { name: 'Active users, last 28 days' }),
      ).toBeVisible();
      await patient(
        drawer.getByRole('region', { name: 'Recent events' }).getByRole('row'),
      ).toHaveCount(3);
    },
  },
  {
    name: 'changes',
    url: '/product/changes',
    ready: async (page) => {
      await patient(page.getByRole('region', { name: 'Changes' })).toBeVisible();
      await patient(page.getByRole('row')).toHaveCount(5);
    },
  },
];

for (const theme of ['light', 'dark'] as const) {
  test.describe(theme, () => {
    test.use({ colorScheme: theme });

    test.beforeEach(async ({ page }) => {
      test.slow();
      // Freeze Date before any navigation/seed, while timers and requestAnimationFrame still run.
      await page.clock.setFixedTime(new Date('2026-10-20T10:00:00+02:00'));
      await page.addInitScript((value) => {
        localStorage.setItem('wrapt.theme', value);
      }, theme);
      await page.goto('/product');
      await signInAs(page, 'Maya Lind');
      await expect(page).toHaveURL('/product');
      await expect(page.locator('html')).toHaveAttribute('data-theme', theme);
    });

    // No masks: the demo data, dates, theme, fonts and pointer position are deterministic.
    for (const { name, url, ready } of cases) {
      test(name, async ({ page }) => {
        if (url !== '/product') await page.goto(url);
        await settled(page, ready);
        await expect(page).toHaveScreenshot(`${name}-${theme}.png`, { fullPage: true });
      });
    }
  });
}
