import { setModuleApi } from '@/data/module-api';
import { onlineManager } from '@tanstack/react-query';
import { screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { http } from 'msw';
import { setupServer } from 'msw/node';
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it } from 'vitest';
import { getDataLayer, setDataLayer } from '@/data/current';
import { handlers } from '@/mocks/handlers';
import { problem } from '@/mocks/http';
import { resetMockInbox } from '@/mocks/inbox';
import { mockState, resetMockState } from '@/mocks/state';
import { resetMockTasks } from '@/mocks/tasks';
import { resetMockThreads } from '@/mocks/threads';
import { signInMock } from '@/shell/states/test-harness';
import { createFixtureServices } from '@/test/fixtures/services';
import { findWord, openList, queryWord } from '@/test/home/words';
import { renderApp } from '@/test/render-app';

/*
 * Finish setting up on Home (PRD-00 SHL-FR-147; mockup `lpSetupRow`; Home Focus plan D8): the word
 * "Finish setting up 2 of 5" for an administrator while steps are to do, and its list of those
 * steps, each opening its Admin screen, with Dismiss where the step allows it.
 */

const server = setupServer(...handlers);
const requests: { method: string; path: string }[] = [];
let signed: ReturnType<typeof signInMock>;

beforeAll(() => {
  server.listen({ onUnhandledFrame: 'error' });
  server.events.on('request:start', ({ request }) => {
    requests.push({ method: request.method, path: new URL(request.url).pathname });
  });
});
afterAll(() => {
  server.close();
});
beforeEach(() => {
  localStorage.clear();
  sessionStorage.clear();
  resetMockState();
  resetMockInbox();
  resetMockTasks();
  resetMockThreads();
  signed = signInMock();
  setModuleApi(signed.api);
  requests.length = 0;
});
afterEach(() => {
  getDataLayer().dispose();
  getDataLayer().queryClient.clear();
  setDataLayer(undefined);
  setModuleApi(undefined);
  server.resetHandlers();
  onlineManager.setOnline(true);
});

const openHome = (role: 'admin' | 'member') =>
  renderApp('/', { services: createFixtureServices({ api: signed.api, role }) });

const card = () => openList('Finish setting up');
const rowOf = async (title: string) => {
  const row = within(await card())
    .getByText(title, { selector: '.lp-it-t' })
    .closest('[data-step]');
  if (!(row instanceof HTMLElement)) throw new Error(`no row for ${title}`);
  return row;
};
const checklistReads = () =>
  requests.filter((r) => r.method === 'GET' && r.path === '/api/v1/admin/instance/checklist');
const writes = () => requests.filter((r) => r.method !== 'GET');

describe('Home: Finish setting up', () => {
  it('says how far setup is on its word, and lists what is still to do for an administrator', async () => {
    await openHome('admin');
    expect(await findWord('Finish setting up')).toHaveAccessibleName(
      /^Finish setting up \d+ of \d+$/,
    );
    const panel = await card();
    expect(within(panel).getByText('Only administrators see this.')).toBeVisible();
    const titles = within(panel)
      .getAllByText(/./, { selector: '.lp-it-t' })
      .map((b) => b.textContent);
    expect(titles).toEqual(['Instance', 'Sign-in and people', 'Plugins', 'Where agents work']);
    // One line each: the ring, the step and what it needs, then Open.
    const row = await rowOf('Plugins');
    expect(row.querySelector('.lp-todo')).not.toBeNull();
    expect(within(row).getByText('Open')).toHaveClass('lp-it-v');
  });

  it('lists the AI accounts step when no account is connected and opens the seat pool', async () => {
    mockState.setup.aiScenario = 'none';
    await openHome('admin');
    expect(within(await rowOf('AI accounts')).getByRole('link', { name: /Open$/ })).toHaveAttribute(
      'href',
      '/admin/threads.pool',
    );
  });

  it('opens each item at its screen', async () => {
    await openHome('admin');
    const open = async (title: string) =>
      within(await rowOf(title)).getByRole('link', { name: /Open$/ });
    expect(await open('Instance')).toHaveAttribute('href', '/admin/instance');
    expect(await open('Sign-in and people')).toHaveAttribute('href', '/admin/signin');
    expect(await open('Plugins')).toHaveAttribute('href', '/admin/plugins');
    expect(await open('Where agents work')).toHaveAttribute('href', '/admin/runners');
  });

  it('dismisses an item and takes its row away', async () => {
    const user = userEvent.setup();
    await openHome('admin');
    const before = /(\d+) of (\d+)$/.exec((await findWord('Finish setting up')).textContent);
    await user.click(
      within(await rowOf('Plugins')).getByRole('button', { name: 'Dismiss: Plugins' }),
    );
    await waitFor(() => {
      const panel = screen.getByRole('region', { name: 'Finish setting up' });
      expect(within(panel).queryByText('Plugins')).toBeNull();
    });
    // A dismissed step is neither done nor to do: the word counts one step fewer.
    await waitFor(async () => {
      expect(await findWord('Finish setting up')).toHaveAccessibleName(
        `Finish setting up ${before?.[1] ?? ''} of ${String(Number(before?.[2]) - 1)}`,
      );
    });
    expect(writes().map((w) => w.path)).toEqual(['/api/v1/admin/instance/steps/plugins:dismiss']);
    expect(mockState.setup.steps.find((s) => s.id === 'plugins')?.state).toBe('dismissed');
  });

  it('does not offer Dismiss on a required step', async () => {
    await openHome('admin');
    expect(within(await rowOf('Instance')).queryByRole('button', { name: /^Dismiss/ })).toBeNull();
  });

  it('keeps the row and says so when the dismissal fails', async () => {
    const user = userEvent.setup();
    server.use(
      http.post('/api/v1/admin/instance/steps/:id\\:dismiss', () => problem(409, 'conflict')),
    );
    await openHome('admin');
    await user.click(
      within(await rowOf('Plugins')).getByRole('button', { name: 'Dismiss: Plugins' }),
    );
    expect(await within(await card()).findByRole('alert')).toHaveTextContent(
      "Couldn't dismiss Plugins",
    );
    expect(within(await rowOf('Plugins')).getByRole('link', { name: /Open$/ })).toBeVisible();
  });

  it('is absent once nothing is left to do', async () => {
    mockState.setup.steps = mockState.setup.steps.map((s) => ({ ...s, state: 'done' as const }));
    await openHome('admin');
    await waitFor(() => {
      expect(checklistReads()).toHaveLength(1);
    });
    await findWord('Needs you');
    expect(queryWord('Finish setting up')).toBeNull();
  });

  it('is absent when only dismissed items remain', async () => {
    mockState.setup.steps = mockState.setup.steps.map((s) =>
      s.state === 'todo' ? { ...s, state: 'dismissed' as const } : s,
    );
    await openHome('admin');
    await waitFor(() => {
      expect(checklistReads()).toHaveLength(1);
    });
    await findWord('Needs you');
    expect(queryWord('Finish setting up')).toBeNull();
  });

  it('is absent for a member, who sends no request for it', async () => {
    await openHome('member');
    await findWord('Needs you');
    expect(queryWord('Finish setting up')).toBeNull();
    expect(requests.filter((r) => r.path.startsWith('/api/v1/admin/instance'))).toEqual([]);
  });
});
