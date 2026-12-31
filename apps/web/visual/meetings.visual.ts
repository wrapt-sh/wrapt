import { expect, test, type Page } from '@playwright/test';
import { loaded } from './loaded.ts';
import { signInAs } from './mock-sign-in.ts';

/**
 * Waits for the screen's own content, no loading indicator, the shell's lazy Threads dot and the
 * fonts; then parks the pointer. The dot is a lazy chunk plus a query, so without this wait it
 * may or may not be in the frame.
 */
async function settled(page: Page, ready: (page: Page) => Promise<void>) {
  await ready(page);
  await expect(page.getByRole('img', { name: 'Agent threads running' })).toBeVisible();
  await expect(page.locator('[role="status"][aria-label^="Loading"]')).toHaveCount(0);
  await loaded(page);
  await page.evaluate(async () => {
    await document.fonts.ready;
  });
  await page.mouse.move(0, 0);
}

const detail = async (page: Page) => {
  await expect(page.getByRole('heading', { level: 2, name: 'Growth sync' })).toBeVisible();
  await expect(page.getByRole('complementary', { name: 'Meeting details' })).toBeVisible();
};

const cases: {
  name: string;
  url: string;
  ready: (page: Page) => Promise<void>;
  /** Hide the pixels of the video frame (a decoder may differ); the overlays stay. */
  hideVideo?: boolean;
}[] = [
  {
    name: 'transcript',
    url: '/meetings/M-41?tab=transcript',
    ready: async (page) => {
      await detail(page);
      await expect(page.getByRole('list', { name: 'Transcript' })).toBeVisible();
    },
  },
  {
    // The mockup's Recording pane: the stage with its overlays, the waveform, the controls and the
    // chapters. The video frame itself is hidden (a decoder may differ); everything else is ours.
    name: 'recording',
    url: '/meetings/M-40?tab=recording',
    ready: async (page) => {
      await expect(
        page.getByRole('heading', { level: 2, name: 'Northwind: pilot week 3 check-in' }),
      ).toBeVisible();
      await expect(page.getByRole('complementary', { name: 'Meeting details' })).toBeVisible();
      await expect(page.getByRole('region', { name: 'Recording' })).toBeVisible();
      await expect(page.getByText('00:00 / 38:00')).toBeVisible();
      // The peaks have arrived: the bars are no longer all the same height.
      await expect
        .poll(() =>
          page
            .locator('.wrapt-wave i')
            .evaluateAll((bars) => new Set(bars.map((b) => (b as HTMLElement).style.height)).size),
        )
        .toBeGreaterThan(3);
    },
    hideVideo: true,
  },
  {
    // A customer call's details rail: the type, the Customer section, the people with their company.
    name: 'rail-customer',
    url: '/meetings/M-40',
    ready: async (page) => {
      await expect(
        page.getByRole('heading', { level: 2, name: 'Northwind: pilot week 3 check-in' }),
      ).toBeVisible();
      const rail = page.getByRole('complementary', { name: 'Meeting details' });
      await expect(rail.getByRole('heading', { name: 'Customer' })).toBeVisible();
      await expect(rail.getByText('Customer call')).toBeVisible();
    },
  },
  {
    // The Add to CRM prompt: a domain the CRM does not know yet.
    name: 'rail-crm-prompt',
    url: '/meetings/M-46',
    ready: async (page) => {
      await expect(page.getByRole('group', { name: 'Add to CRM' })).toBeVisible();
    },
  },
  {
    // A recurring meeting: the rail's Series section and the Summary's follow-ups from last time.
    name: 'summary-followups',
    url: '/meetings/M-48',
    ready: async (page) => {
      await expect(page.getByRole('heading', { level: 2, name: 'Weekly planning' })).toBeVisible();
      await expect(page.getByRole('heading', { name: 'Follow-ups from last time' })).toBeVisible();
      const rail = page.getByRole('complementary', { name: 'Meeting details' });
      await expect(rail.getByRole('heading', { name: 'Series' })).toBeVisible();
      await expect(rail.getByRole('button', { name: 'Series settings' })).toBeEnabled();
    },
  },
  {
    // The series settings menu (organiser's view: every item is on offer).
    name: 'series-menu',
    url: '/meetings/M-48',
    ready: async (page) => {
      await expect(page.getByRole('heading', { level: 2, name: 'Weekly planning' })).toBeVisible();
      const rail = page.getByRole('complementary', { name: 'Meeting details' });
      await expect(rail.getByRole('button', { name: 'Series settings' })).toBeEnabled();
      await rail.getByRole('button', { name: 'Series settings' }).click();
      await expect(page.getByRole('menuitemradio', { name: 'Import as usual' })).toBeChecked();
    },
  },
  {
    // The Calls list with filters on and the Filters panel open.
    name: 'calls-filters',
    url: '/meetings?from=2026-10-01&open=true',
    ready: async (page) => {
      await page.getByRole('button', { name: /^Filters/ }).click();
      await expect(page.getByRole('dialog', { name: 'Filters' })).toBeVisible();
      await expect(
        page.getByRole('button', { name: 'Remove filter From: 2026-10-01' }),
      ).toBeVisible();
    },
  },
  {
    // The More menu of an owner: the transcript downloads and Delete.
    name: 'meeting-menu',
    url: '/meetings/M-41',
    ready: async (page) => {
      await detail(page);
      await page.getByRole('button', { name: 'More actions' }).click();
      await expect(page.getByRole('menuitem', { name: 'Delete meeting' })).toBeVisible();
    },
  },
  {
    name: 'meeting-actions',
    url: '/meetings/M-41?tab=actions',
    ready: async (page) => {
      await detail(page);
      await expect(page.getByRole('list', { name: 'Action items' })).toBeVisible();
    },
  },
  {
    name: 'actions',
    // Everyone: Maya's own list is empty, which would not show the table.
    url: '/meetings/actions?owner=all',
    ready: async (page) => {
      await expect(
        page.getByRole('region', { name: 'Action items from recorded calls' }),
      ).toBeVisible();
      await expect(page.getByRole('table')).toBeVisible();
      await expect(page.getByText(/not yet tasks · /)).toBeVisible();
      // Each linked task's glyph and status come from its own request, after the table: without
      // this wait the rows render with or without them from run to run.
      const table = page.getByRole('table');
      for (const [key, status] of [
        ['T-21', 'In progress'],
        ['T-22', 'In review'],
        ['T-23', 'In progress'],
      ] as const) {
        await expect(
          table.getByRole('row').filter({ hasText: key }).getByText(status),
        ).not.toHaveCount(0);
      }
    },
  },
  {
    name: 'recorder',
    url: '/meetings/recorder',
    ready: async (page) => {
      await expect(page.getByRole('heading', { name: 'Connected' })).toBeVisible();
      await expect(page.getByRole('heading', { name: 'Rules' })).toBeVisible();
    },
  },
];

for (const theme of ['light', 'dark'] as const) {
  test.describe(theme, () => {
    test.use({ colorScheme: theme });

    test.beforeEach(async ({ page }) => {
      // Freeze Date before any navigation/seed, while timers and requestAnimationFrame still run.
      await page.clock.setFixedTime(new Date('2026-10-20T10:00:00+02:00'));
      await page.addInitScript((value) => {
        localStorage.setItem('wrapt.theme', value);
      }, theme);
      await page.goto('/meetings');
      await signInAs(page, 'Maya Lind');
      await expect(page).toHaveURL('/meetings');
      await expect(page.locator('html')).toHaveAttribute('data-theme', theme);
    });

    // The demo data, dates, theme, fonts and pointer position are deterministic; only a video frame is hidden.
    for (const { name, url, ready, hideVideo } of cases) {
      test(name, async ({ page }) => {
        if (url !== '/meetings') await page.goto(url);
        await settled(page, ready);
        if (hideVideo) {
          await page.addStyleTag({
            content: '.wrapt-stage video { visibility: hidden !important; }',
          });
        }
        await expect(page).toHaveScreenshot(`${name}-${theme}.png`);
      });
    }
  });
}

/*
 * The details rail's Project section (PJ4S, ADR-0112, mockup `meetingShare()`): isolation on through
 * the mock's localStorage opt-in, so the meeting shows its home project. M-41 lives in Default and is
 * shared with Fernhill; M-42 is a restricted 1:1.
 */
const shareCases: {
  name: string;
  url: string;
  ready: (page: Page) => Promise<void>;
}[] = [
  {
    name: 'meeting-shared',
    url: '/default/meetings/M-41',
    ready: async (page) => {
      await detail(page);
      const rail = page.getByRole('complementary', { name: 'Meeting details' });
      await expect(rail.getByRole('heading', { name: /^Project/ })).toBeVisible();
      await expect(rail.getByRole('list', { name: 'Shared with' })).toBeVisible();
    },
  },
  {
    name: 'meeting-share-menu',
    url: '/default/meetings/M-41',
    ready: async (page) => {
      await detail(page);
      const rail = page.getByRole('complementary', { name: 'Meeting details' });
      await rail.getByRole('button', { name: 'Share' }).click();
      await expect(page.getByRole('menuitem', { name: /Halcyon/ })).toBeVisible();
      await expect(page.getByRole('menuitem', { name: /Meetings is off/ })).toBeDisabled();
    },
  },
  {
    name: 'meeting-restricted',
    url: '/default/meetings/M-42',
    ready: async (page) => {
      await expect(
        page.getByRole('heading', { level: 2, name: 'Maya and Tom: 1:1' }),
      ).toBeVisible();
      const rail = page.getByRole('complementary', { name: 'Meeting details' });
      await expect(rail.getByText(/A restricted meeting is visible only/)).toBeVisible();
    },
  },
];

for (const theme of ['light', 'dark'] as const) {
  test.describe(`projects on, ${theme}`, () => {
    test.use({ colorScheme: theme });

    for (const { name, url, ready } of shareCases) {
      test(name, async ({ page }) => {
        await page.clock.setFixedTime(new Date('2026-10-20T10:00:00+02:00'));
        await page.addInitScript((value) => {
          localStorage.setItem('wrapt.theme', value);
          localStorage.setItem('wrapt.mock.projects', 'mockup');
        }, theme);
        await page.goto(url);
        await signInAs(page, 'Maya Lind');
        await expect(page.locator('html')).toHaveAttribute('data-theme', theme);
        await settled(page, ready);
        await expect(page).toHaveScreenshot(`${name}-${theme}.png`);
      });
    }
  });
}
