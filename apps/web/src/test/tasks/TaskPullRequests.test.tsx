import { act, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import type { CodeLink } from '@wrapt/api-client/platform';
import { setupServer } from 'msw/node';
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it } from 'vitest';
import { subscribedTopics, wsHandlers } from '@/mocks/realtime';
import { emitCodeLinkChange } from '@/mocks/tasks';
import { runAxe } from '@/test/axe';
import {
  handlers,
  mockTasks,
  openTasks,
  startTasksRealtime,
  stopTasksWorld,
  tasksWorld,
} from '@/test/tasks-app';

const server = setupServer(...handlers, ...wsHandlers);
beforeAll(() => {
  server.listen({ onUnhandledFrame: 'error' });
});
afterAll(() => {
  server.close();
});
afterEach(() => {
  server.resetHandlers();
  stopTasksWorld();
});
let client: ReturnType<typeof tasksWorld>;
beforeEach(() => {
  client = tasksWorld();
});

const at = '2026-10-24T10:00:00Z';
function link(partial: Partial<CodeLink> & Pick<CodeLink, 'id'>): CodeLink {
  const number = partial.number === undefined ? 1 : partial.number;
  return {
    kind: 'pr',
    provider: 'github',
    repository: { id: 1, full_name: 'acme-example/app' },
    number,
    branch: null,
    url: `https://github.com/acme-example/app/pull/${String(number)}`,
    title: 'Fictional change',
    state: 'open',
    closing: true,
    source: 'api',
    author: { login: 'sam-example', user: null },
    created_at: at,
    updated_at: at,
    ...partial,
  };
}
function seedLinks(...links: CodeLink[]) {
  mockTasks.codeLinks.set('T-1', links);
}
const states = [
  link({ id: 'p-draft', number: 11, state: 'draft', title: 'Draft change' }),
  link({ id: 'p-open', number: 12, state: 'open', title: 'Open change' }),
  link({ id: 'p-merged', number: 13, state: 'merged', title: 'Merged change' }),
  link({ id: 'p-closed', number: 14, state: 'closed', title: 'Closed change' }),
];
async function ready(live = false) {
  if (live) startTasksRealtime();
  await openTasks('/tasks/T-1', client);
  const panel = await screen.findByRole('region', { name: 'Task T-1' });
  await within(panel).findByRole('button', { name: 'Edit description' });
  if (live)
    await waitFor(() => {
      expect(subscribedTopics()).toContain('collection:tasks');
    });
  return within(await within(panel).findByRole('region', { name: 'Pull requests' }));
}

/** The Links "+" menu is the one place to add one: "Link pull request" opens the URL field. */
async function addLink(user: ReturnType<typeof userEvent.setup>) {
  await user.click(await screen.findByRole('button', { name: 'Add link' }));
  await user.click(await screen.findByRole('menuitem', { name: 'Link pull request' }));
}

describe('Pull requests in Links (WK3 D13)', { timeout: 15_000 }, () => {
  it('shows no empty filler and offers Link pull request in the Links menu, after the relations', async () => {
    const section = await ready();
    expect(section.queryByText('No pull requests yet.')).toBeNull();
    expect(section.queryByRole('button', { name: 'Link pull request' })).toBeNull();
    await userEvent.setup().click(await screen.findByRole('button', { name: 'Add link' }));
    expect(await screen.findByRole('menuitem', { name: 'Link pull request' })).toBeEnabled();
    const ids = [
      ...document.querySelectorAll('#resources #relations, #resources #pull-requests'),
    ].map((el) => el.id);
    expect(ids).toEqual(['relations', 'pull-requests']);
  });

  it('renders one row per pull request with its state pill, number, title and link', async () => {
    seedLinks(...states);
    const section = await ready();
    for (const [number, title, pill] of [
      [11, 'Draft change', 'Draft'],
      [12, 'Open change', 'Open'],
      [13, 'Merged change', 'Merged'],
      [14, 'Closed change', 'Closed'],
    ] as const) {
      const row = within(
        await section.findByRole('link', { name: new RegExp(`#${String(number)}`) }),
      );
      expect(row.getByText(`acme-example/app#${String(number)}`)).toBeVisible();
      expect(row.getByText(title)).toBeVisible();
      expect(row.getByText(pill)).toBeVisible();
    }
    const anchor = section.getByRole('link', { name: /#12/ });
    expect(anchor).toHaveAttribute('href', 'https://github.com/acme-example/app/pull/12');
    expect(anchor).toHaveAttribute('target', '_blank');
    expect(anchor).toHaveAttribute('rel', expect.stringContaining('noreferrer'));
    expect(await runAxe(document.body)).toEqual([]);
  });

  it('names the Wrapt user when the login is mapped and the login otherwise, never an id', async () => {
    seedLinks(
      link({
        id: 'mapped',
        number: 21,
        author: {
          login: 'maya-example',
          user: { id: '0192f3a0-0000-7000-8000-000000000001', name: 'Maya Lind' },
        },
      }),
      link({ id: 'plain', number: 22, author: { login: 'sam-example', user: null } }),
    );
    const section = await ready();
    expect(await section.findByText('Maya Lind')).toBeVisible();
    expect(section.queryByText('maya-example')).toBeNull();
    expect(section.getByText('sam-example')).toBeVisible();
    expect(section.queryByText(/0192f3a0/)).toBeNull();
  });

  it('marks non-closing links as Related', async () => {
    seedLinks(
      link({ id: 'closing', number: 31, closing: true }),
      link({ id: 'related', number: 32, closing: false }),
    );
    const section = await ready();
    const related = await section.findByRole('link', { name: /#32/ });
    expect(within(related).getByText('Related')).toBeVisible();
    expect(within(section.getByRole('link', { name: /#31/ })).queryByText('Related')).toBeNull();
  });

  it('lists branch rows only for branches without a pull request on the same head', async () => {
    seedLinks(
      link({ id: 'pr', number: 41, branch: 'feature/with-pr' }),
      link({
        id: 'b1',
        kind: 'branch',
        number: null,
        title: null,
        state: 'active',
        url: 'https://github.com/acme-example/app/tree/feature/with-pr',
        branch: 'feature/with-pr',
      }),
      link({
        id: 'b2',
        kind: 'branch',
        number: null,
        title: null,
        state: 'active',
        url: 'https://github.com/acme-example/app/tree/feature/lonely',
        branch: 'feature/lonely',
      }),
    );
    const section = await ready();
    expect(await section.findByText('feature/lonely')).toBeVisible();
    expect(section.queryByText('feature/with-pr')).toBeNull();
    expect(section.getByRole('link', { name: /feature\/lonely/ })).toHaveAttribute(
      'href',
      'https://github.com/acme-example/app/tree/feature/lonely',
    );
  });

  it('links a pull request by URL with Enter and shows it', async () => {
    const section = await ready();
    const user = userEvent.setup();
    await addLink(user);
    await user.type(
      section.getByRole('textbox', { name: 'Pull request URL' }),
      'https://github.com/acme-example/app/pull/42{Enter}',
    );
    expect(await section.findByRole('link', { name: /#42/ })).toBeVisible();
    expect(section.queryByRole('textbox', { name: 'Pull request URL' })).toBeNull();
    const write = mockTasks.writes.find((w) => w.path.endsWith('/code-links'));
    expect(write?.body).toEqual({ url: 'https://github.com/acme-example/app/pull/42' });
    expect(write?.idempotencyKey).toBeTruthy();
  });

  it.each([
    ['https://example.com/not-a-pull', 'That is not a GitHub pull request URL.'],
    [
      'https://github.com/acme-example/app/pull/9999',
      'The Wrapt GitHub App cannot see that pull request.',
    ],
  ])('shows the inline error for %s', async (url, message) => {
    const section = await ready();
    const user = userEvent.setup();
    await addLink(user);
    const field = section.getByRole('textbox', { name: 'Pull request URL' });
    await user.type(field, `${url}{Enter}`);
    expect(await section.findByRole('alert')).toHaveTextContent(message);
    expect(field).toHaveAttribute('aria-invalid', 'true');
    expect(field).toHaveValue(url);
  });

  it('says GitHub is unavailable on a 503', async () => {
    mockTasks.githubDown = true;
    const section = await ready();
    const user = userEvent.setup();
    await addLink(user);
    await user.type(
      section.getByRole('textbox', { name: 'Pull request URL' }),
      'https://github.com/acme-example/app/pull/42{Enter}',
    );
    expect(await section.findByRole('alert')).toHaveTextContent(
      'GitHub is unavailable. Try again shortly.',
    );
  });

  it('cancels the field with Escape without linking', async () => {
    const section = await ready();
    const user = userEvent.setup();
    await addLink(user);
    await user.type(
      section.getByRole('textbox', { name: 'Pull request URL' }),
      'https://git{Escape}',
    );
    expect(section.queryByRole('textbox', { name: 'Pull request URL' })).toBeNull();
    expect(mockTasks.writes.some((w) => w.path.endsWith('/code-links'))).toBe(false);
  });

  it('unlinks a pull request with the keyboard-reachable button', async () => {
    seedLinks(link({ id: 'only', number: 51 }));
    const section = await ready();
    const user = userEvent.setup();
    await section.findByRole('link', { name: /#51/ });
    // Tab order inside the section: the row link, then its unlink button.
    section.getByRole('link', { name: /#51/ }).focus();
    await user.tab();
    const unlink = section.getByRole('button', { name: 'Unlink acme-example/app#51' });
    expect(unlink).toHaveFocus();
    await user.keyboard('{Enter}');
    await waitFor(() => {
      expect(section.queryByRole('link', { name: /#51/ })).toBeNull();
    });
    expect(section.queryByText('No pull requests yet.')).toBeNull();
    const write = mockTasks.writes.find((w) => w.method === 'DELETE');
    expect(write?.path).toBe('/api/v1/tasks/T-1/code-links/only');
  });

  it('refetches on a realtime change frame even when the task version is unchanged', async () => {
    const section = await ready(true);
    expect(section.queryByText('No pull requests yet.')).toBeNull();
    const version = mockTasks.items.get('T-1')?.version;
    seedLinks(link({ id: 'live', number: 61, title: 'Arrived live' }));
    act(() => {
      emitCodeLinkChange('T-1');
    });
    expect(await section.findByText('Arrived live')).toBeVisible();
    expect(mockTasks.items.get('T-1')?.version).toBe(version);
    seedLinks(link({ id: 'live', number: 61, title: 'Arrived live', state: 'merged' }));
    act(() => {
      emitCodeLinkChange('T-1');
    });
    expect(await section.findByText('Merged')).toBeVisible();
  });
});
