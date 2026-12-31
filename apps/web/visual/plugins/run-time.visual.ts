import { readFileSync, writeFileSync } from 'node:fs';
import { resolve } from 'node:path';
import {
  expect,
  test,
  type Browser,
  type Page,
  type PlaywrightTestOptions,
} from '@playwright/test';
import { signInAs, signInButton } from '../mock-sign-in.ts';

/*
 * Plugins that the page loads (`visual/plugins/build.ts`), with the security headers of the build.
 * Tasks has to look the same as when it is a part of the build: both are drawn here and compared
 * with each other, so there are no saved pictures. 1440x900, light and dark, the clock is frozen.
 */
interface Installed {
  id: string;
  web?: unknown;
}
const installed = JSON.parse(
  readFileSync(resolve(import.meta.dirname, '../../dist-visual-plugins/installed.json'), 'utf8'),
) as Installed[];
const [tasks, counters] = installed as [Installed, Installed];
const builtInURL = `http://127.0.0.1:${String(Number(process.env.WRAPT_VISUAL_PORT ?? '4710') + 3)}`;

type Theme = 'light' | 'dark';
type Settings = Pick<PlaywrightTestOptions, 'viewport' | 'locale' | 'timezoneId'>;

async function open(page: Page, url: string, theme: Theme, plugins: readonly Installed[]) {
  const problems: string[] = [];
  page.on('console', (message) => {
    if (/content security policy|refused to|failed to load module/i.test(message.text()))
      problems.push(message.text());
  });
  await page.clock.setFixedTime(new Date('2026-10-20T10:00:00+02:00'));
  await page.addInitScript(
    ([value, list]) => {
      localStorage.setItem('wrapt.theme', value);
      localStorage.setItem('wrapt.mock.installed', list);
      localStorage.setItem('wrapt.pwa-hint', '1');
    },
    [theme, JSON.stringify(plugins)] as const,
  );
  await page.goto(url);
  await signInAs(page, 'Maya Lind');
  await expect(signInButton(page)).toHaveCount(0);
  await expect(page.locator('html')).toHaveAttribute('data-theme', theme);
  return problems;
}

/** A picture of a page that has come to rest. */
async function picture(page: Page): Promise<Buffer> {
  await expect(page.getByRole('status').filter({ hasText: /^(Loading|Reading)/ })).toHaveCount(0);
  await expect(page.locator('[role="status"][aria-label^="Loading"]')).toHaveCount(0);
  await expect(page.locator('[data-person-avatar="loading"]')).toHaveCount(0);
  await page.evaluate(async () => {
    await document.fonts.ready;
  });
  await page.mouse.move(0, 0);
  let last = await page.screenshot({ animations: 'disabled', caret: 'hide' });
  await expect(async () => {
    const next = await page.screenshot({ animations: 'disabled', caret: 'hide' });
    const rests = next.equals(last);
    last = next;
    expect(rests).toBe(true);
  }).toPass();
  return last;
}

/** Another window with the same settings, and nothing of the first. */
const another = (browser: Browser, theme: Theme, { viewport, locale, timezoneId }: Settings) =>
  browser.newPage({
    viewport: viewport ?? null,
    locale: locale ?? 'en-US',
    timezoneId: timezoneId ?? 'Europe/Berlin',
    colorScheme: theme,
  });

/** The last to come are the name of the person who created it, and the field that starts a thread. */
async function taskIsThere(page: Page) {
  const task = page.getByRole('region', { name: 'Task T-301', exact: true });
  await expect(task.getByText(/^Created .+ by Maya Lind/)).toBeVisible();
  await expect(task.getByRole('button', { name: 'Start thread' })).toBeVisible();
}

const SCREENS: readonly { name: string; path: string; ready: (page: Page) => Promise<void> }[] = [
  {
    name: 'board',
    path: '/tasks',
    ready: (page) => expect(page.getByRole('listitem').first()).toBeVisible(),
  },
  {
    name: 'list',
    path: '/tasks?view=list',
    ready: (page) => expect(page.getByRole('row').nth(3)).toBeVisible(),
  },
  {
    name: 'drawer',
    path: '/tasks?peek=T-301',
    ready: taskIsThere,
  },
  {
    name: 'page',
    path: '/tasks/T-301',
    ready: taskIsThere,
  },
  {
    name: 'new-task',
    path: '/tasks?new=1',
    ready: (page) => expect(page.getByRole('dialog')).toBeVisible(),
  },
];

for (const theme of ['light', 'dark'] as const) {
  test.describe(theme, () => {
    test.use({ colorScheme: theme });

    for (const { name, path, ready } of SCREENS) {
      test(`Tasks loaded by the page looks like Tasks in the build: ${name}`, async ({
        page,
        browser,
        viewport,
        locale,
        timezoneId,
      }, info) => {
        const settings = { viewport, locale, timezoneId };
        const problems = await open(page, path, theme, [tasks]);
        await ready(page);
        const runTime = await picture(page);
        expect(problems).toEqual([]);

        const other = await another(browser, theme, settings);
        // No `web`: its screens are in this build.
        await open(other, `${builtInURL}${path}`, theme, [{ ...tasks, web: undefined }]);
        await ready(other);
        const builtIn = await picture(other);
        await other.close();

        // For the report of a failure.
        writeFileSync(info.outputPath('run-time.png'), runTime);
        writeFileSync(info.outputPath('built-in.png'), builtIn);
        expect(runTime.equals(builtIn), 'the two pictures are the same').toBe(true);
      });
    }

    test('the pages of the app keep their looks when a plugin brings its styles', async ({
      page,
      browser,
      viewport,
      locale,
      timezoneId,
    }, info) => {
      const settings = { viewport, locale, timezoneId };
      const without = await another(browser, theme, settings);
      const pages = [
        ['/loops/L-4', '2 drafts waiting for approval'],
        ['/admin/projects', 'Shared by every project'],
        ['/loops', 'Look for library updates'],
      ] as const;
      for (const [i, [path, text]] of pages.entries()) {
        const main = async (tab: Page, plugins: readonly Installed[]) => {
          const url = new URL(path, info.project.use.baseURL).href;
          await (i === 0 ? open(tab, url, theme, plugins) : tab.goto(url));
          await expect(tab.getByText(text).first()).toBeVisible();
          await picture(tab);
          return tab.getByRole('main').screenshot({ animations: 'disabled', caret: 'hide' });
        };
        const [alone, together] = [await main(without, []), await main(page, [counters])];
        writeFileSync(info.outputPath(`alone-${String(i)}.png`), alone);
        writeFileSync(info.outputPath(`together-${String(i)}.png`), together);
        expect(alone.equals(together), `${path} looks the same`).toBe(true);
      }
      await expect(page.locator('link[rel="stylesheet"][href^="/plugins/"]')).toHaveCount(1);
      await without.close();
    });

    test('Counters has its screen, and a section in a task of the other plugin', async ({
      page,
    }) => {
      const problems = await open(page, '/counters', theme, [tasks, counters]);
      await expect(page.getByText('Coffees before the release')).toBeVisible();
      await page.getByRole('link', { name: 'Tasks', exact: true }).click();
      await expect(page.getByRole('listitem').first()).toBeVisible();
      await page.goto('/tasks/T-301');
      const section = page.getByRole('region', { name: 'Counters' });
      await expect(section.getByText('Coffees before the release')).toBeVisible();
      expect(problems).toEqual([]);
    });
  });
}
