import { act, screen, waitFor, within } from '@testing-library/react';
import { http, HttpResponse } from 'msw';
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it } from 'vitest';
import { page, userEvent } from 'vitest/browser';
import { clearClientState } from '@/data/session';
import { startMockWorker, worker } from '@/mocks/browser';
import { resetMockComments } from '@/mocks/comments';
import { resetMockLinks } from '@/mocks/links';
import { seedTaskSamples } from '@/mocks/task-samples';
import { seedDemoTasks } from '@/mocks/tasks-demo';
import { resetMockThreads } from '@/mocks/threads';
import { runAxe } from '@/test/axe';
import { mockTasks, openTasks, stopTasksWorld, tasksWorld } from '@/test/tasks-app';

/*
 * The task view's layout in a real browser: the rail
 * beside the work, and one column on a narrow window. The tasks are the nine samples.
 */
beforeAll(() => startMockWorker());
afterAll(() => worker.stop());
let client: ReturnType<typeof tasksWorld>;
beforeEach(async () => {
  client = tasksWorld(['tasks.enabled', 'threads.enabled']);
  seedDemoTasks();
  seedTaskSamples();
  await page.viewport(1440, 900);
});
afterEach(async () => {
  worker.resetHandlers();
  stopTasksWorld();
  // The agent field keeps unsent words for the session.
  await clearClientState();
  resetMockThreads();
  resetMockComments();
  resetMockLinks();
  await page.viewport(1440, 900);
});

const SLOW = { timeout: 15_000 };
async function view(surface: 'drawer' | 'page', key: string) {
  const app = await openTasks(
    surface === 'drawer' ? `/tasks?peek=${key}` : `/tasks/${key}`,
    client,
    true,
  );
  const panel = await screen.findByRole('region', { name: `Task ${key}` }, SLOW);
  await within(panel).findByRole('button', { name: 'Edit description' }, SLOW);
  await within(panel).findByRole('button', { name: 'Start thread' }, SLOW);
  await waitFor(() => {
    expect(panel.querySelector('[role="status"][aria-label^="Loading"]')).toBeNull();
  }, SLOW);
  const scroller = panel.querySelector<HTMLElement>('[data-page-scroll]');
  const rail = panel.querySelector<HTMLElement>('[data-slot="task-rail"]');
  if (!scroller || !rail) throw new Error('Missing task columns');
  return { ...app, panel, scroller, rail };
}
const box = (element: Element) => element.getBoundingClientRect();

describe('The rail beside the work', { timeout: 60_000 }, () => {
  it.each([
    ['drawer', 264],
    ['page', 300],
  ] as const)(
    'stays in view in the %s while the work scrolls, and scrolls by itself',
    async (surface, width) => {
      const { panel, scroller, rail } = await view(surface, 'T-503');
      expect(scroller).toHaveAttribute('data-layout', 'rail');
      expect(box(rail).width).toBeCloseTo(width, 0);
      const top = box(rail).top;
      expect(box(rail).bottom).toBeCloseTo(box(scroller).bottom, 0);
      const description = panel.querySelector('#description') as Element;
      const before = box(description).top;
      act(() => {
        scroller.scrollTop = 400;
      });
      expect(box(description).top).toBeCloseTo(before - 400, 0);
      expect(box(rail).top).toBeCloseTo(top, 0);
      // A long rail has a scroll of its own, which does not move the work.
      expect(rail.scrollHeight).toBeGreaterThan(rail.clientHeight);
      act(() => {
        rail.scrollTop = rail.scrollHeight;
      });
      const made = within(rail).getByText(/^Created /);
      expect(box(made).bottom).toBeLessThanOrEqual(box(rail).bottom);
      expect(scroller.scrollTop).toBe(400);
    },
  );

  it('keeps Created at the foot of a short rail', async () => {
    const { rail } = await view('drawer', 'T-501');
    expect(rail.scrollHeight).toBe(rail.clientHeight);
    const updated = within(rail).getByText(/^Updated/);
    expect(box(rail).bottom - box(updated).bottom).toBeCloseTo(16, 0);
  });

  it('is 800 px wide, and a window under 600 px is all drawer', async () => {
    const { panel } = await view('drawer', 'T-501');
    const drawer = panel.closest('[role="dialog"]') as Element;
    await waitFor(() => {
      expect(box(drawer).width).toBeCloseTo(800, 0);
    });
    await page.viewport(590, 900);
    await waitFor(() => {
      expect(box(drawer).width).toBeCloseTo(590, 0);
    });
  });
});

describe('Starting an agent without scrolling past the brief', { timeout: 60_000 }, () => {
  it.each(['T-503', 'T-506', 'T-509'] as const)(
    'shows the whole agent box of %s at 1440 x 900 in the drawer and on the page',
    async (key) => {
      for (const surface of ['drawer', 'page'] as const) {
        const { scroller, panel, unmount } = await view(surface, key);
        expect(scroller.scrollTop).toBe(0);
        const start = within(panel).getByRole('button', { name: 'Start thread' });
        expect(box(start).bottom, surface).toBeLessThan(box(scroller).bottom);
        unmount();
      }
    },
  );

  it('cuts a long description, shows it on request and cuts it again', async () => {
    const { panel } = await view('drawer', 'T-503');
    const description = panel.querySelector('#description') as HTMLElement;
    const more = within(description).getByRole('button', { name: 'Show full description' });
    expect(more).toHaveAttribute('aria-expanded', 'false');
    const cut = box(description).height;
    await userEvent.click(more);
    const less = within(description).getByRole('button', { name: 'Show less' });
    expect(less).toHaveAttribute('aria-expanded', 'true');
    expect(box(description).height).toBeGreaterThan(cut * 3);
    await userEvent.click(less);
    expect(box(description).height).toBeCloseTo(cut, 0);
  });

  it('leaves a short description whole', async () => {
    const { panel } = await view('drawer', 'T-502');
    const description = panel.querySelector('#description') as HTMLElement;
    expect(within(description).queryByRole('button', { name: /^Show/ })).toBeNull();
    expect(description.querySelector('[data-cut]')).toBeNull();
  });

  it('opens the cut part when the keyboard reaches something in it', async () => {
    const { panel } = await view('drawer', 'T-503');
    const description = panel.querySelector('#description') as HTMLElement;
    // "Write them down in [[N-2]]" is in the last paragraph.
    const link = within(description).getByRole('link', { name: /N-2/ });
    await waitFor(() => {
      expect(within(panel).getByRole('heading', { name: /^Usage-based/ })).toHaveFocus();
    });
    act(() => {
      link.focus();
    });
    await waitFor(() => {
      expect(description.querySelector('[data-cut]')).toBeNull();
    });
    expect(link).toHaveFocus();
  });
});

describe('A narrow window', { timeout: 60_000 }, () => {
  it.each([1440, 1024, 900, 768, 600, 390, 360])(
    'has no sideways scroll at %i px, in the drawer and on the page',
    async (width) => {
      await page.viewport(width, 844);
      for (const key of ['T-503', 'T-506', 'T-509'])
        for (const surface of ['drawer', 'page'] as const) {
          const { panel, scroller, unmount } = await view(surface, key);
          const more = within(panel).queryByRole('button', { name: 'Show full description' });
          if (more) await userEvent.click(more);
          expect(scroller.scrollWidth, `${key} ${surface}`).toBeLessThanOrEqual(
            scroller.clientWidth,
          );
          expect(document.documentElement.scrollWidth).toBeLessThanOrEqual(width);
          expect(box(panel).right).toBeLessThanOrEqual(width + 0.5);
          unmount();
        }
    },
  );

  it('is one column: title, properties, work, links, created', async () => {
    await page.viewport(390, 844);
    const { panel, scroller } = await view('page', 'T-503');
    expect(scroller).toHaveAttribute('data-layout', 'narrow');
    const tops = [
      within(panel).getByRole('heading', { name: /^Usage-based billing/ }),
      within(panel).getByRole('heading', { name: 'Properties' }),
      panel.querySelector('#details'),
      panel.querySelector('#description'),
      panel.querySelector('#threads'),
      panel.querySelector('#sub-tasks'),
      panel.querySelector('#activity'),
      within(panel).getByRole('heading', { name: 'Links' }),
      within(panel).getByText(/^Created /),
    ].map((element) => box(element as Element).top);
    expect(tops).toEqual(tops.toSorted((a, b) => a - b));
    // Two columns of properties; one when there is no room for two.
    const value = (name: RegExp) => box(within(panel).getByRole('button', { name })).top;
    expect(value(/^Set status:/)).toBeCloseTo(value(/^Set priority:/), 0);
  });

  it('gives every control of the rail 40 px for a finger on a phone', async () => {
    await page.viewport(390, 844);
    const { rail } = await view('page', 'T-506');
    // A property's button covers its whole value cell.
    const targets = [
      ...rail.querySelectorAll('dd, summary, [data-detail-field] :is(button, input)'),
    ];
    expect(targets.length).toBeGreaterThanOrEqual(13);
    for (const target of targets)
      expect(box(target).height, target.outerHTML.slice(0, 160)).toBeGreaterThanOrEqual(40);
  });

  it('carries the words to the composer step of Threads on a phone', async () => {
    await page.viewport(390, 844);
    const { panel, router } = await view('page', 'T-506');
    const label = 'Ask an agent to work on T-506';
    await userEvent.fill(within(panel).getByRole('textbox', { name: label }), 'With a plan first');
    await userEvent.click(within(panel).getByRole('button', { name: 'More options in Threads' }));
    expect(
      await screen.findByRole('textbox', { name: 'Message for a new thread' }, SLOW),
    ).toHaveValue('With a plan first');
    expect(router.state.location.search).toMatchObject({ new: 1 });
  });

  it('keeps unfinished words when the window crosses the breakpoint', async () => {
    const { panel, scroller } = await view('page', 'T-502');
    const ask = within(panel).getByRole('textbox', { name: 'Ask an agent to work on T-502' });
    await userEvent.fill(ask, 'Half a thought');
    await userEvent.click(within(panel).getByRole('button', { name: 'Add link' }));
    await userEvent.click(await screen.findByRole('menuitem', { name: 'Link pull request' }));
    const url = await within(panel).findByRole('textbox', { name: 'Pull request URL' });
    await userEvent.fill(url, 'https://github.com/acme-example/bil');
    await page.viewport(600, 900);
    await waitFor(() => {
      expect(scroller).toHaveAttribute('data-layout', 'narrow');
    });
    expect(within(panel).getByRole('textbox', { name: 'Pull request URL' })).toHaveValue(
      'https://github.com/acme-example/bil',
    );
    expect(ask).toBeInTheDocument();
    expect(ask).toHaveValue('Half a thought');
  });

  it('keeps an unfinished "other" value and a refused field when it crosses', async () => {
    const { panel, scroller } = await view('page', 'T-505');
    const campaign = within(panel).getByRole('textbox', { name: 'Campaign' });
    worker.use(
      http.patch('/api/v1/tasks/T-505', () =>
        HttpResponse.json(
          {
            code: 'validation_failed',
            status: 422,
            errors: [
              { pointer: '/custom/campaign', message: 'Unknown campaign.', code: 'invalid' },
            ],
          },
          { status: 422 },
        ),
      ),
    );
    await userEvent.fill(campaign, 'Winter');
    await userEvent.click(within(panel).getByRole('button', { name: /^Channels:/ }));
    await userEvent.fill(await screen.findByRole('textbox', { name: 'Other Channels' }), 'podca');
    await within(panel).findByText('Unknown campaign.');
    await page.viewport(600, 900);
    await waitFor(() => {
      expect(scroller).toHaveAttribute('data-layout', 'narrow');
    });
    expect(campaign).toBeInTheDocument();
    expect(campaign).toHaveValue('Winter');
    expect(within(panel).getByText('Unknown campaign.')).toBeVisible();
    expect(screen.getByRole('textbox', { name: 'Other Channels' })).toHaveValue('podca');
  });
});

describe('The keyboard and assistive technology', { timeout: 60_000 }, () => {
  it('does not take the letters of the agent field for shortcuts', async () => {
    const { panel } = await view('drawer', 'T-502');
    const ask = within(panel).getByRole('textbox', { name: 'Ask an agent to work on T-502' });
    await userEvent.click(ask);
    await userEvent.keyboard('spatld');
    expect(ask).toHaveValue('spatld');
    expect(screen.queryByRole('listbox')).toBeNull();
    expect(mockTasks.writes).toEqual([]);
    // The same letter outside a field still opens the picker of the property.
    act(() => {
      ask.blur();
      panel.focus();
    });
    await userEvent.keyboard('p');
    expect(await screen.findByRole('listbox')).toBeInTheDocument();
  });

  it.each([
    ['light', 1440],
    ['dark', 1440],
    ['light', 390],
  ] as const)('has no axe violations in %s at %i px', async (theme, width) => {
    document.documentElement.dataset.theme = theme;
    await page.viewport(width, 900);
    const surface = width < 600 ? 'page' : 'drawer';
    for (const key of ['T-502', 'T-506']) {
      const { panel, unmount } = await view(surface, key);
      expect(await runAxe(panel), key).toEqual([]);
      unmount();
    }
    delete document.documentElement.dataset.theme;
  });
});
