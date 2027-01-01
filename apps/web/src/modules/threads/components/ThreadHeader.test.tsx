import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { render, screen, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import type { AnchorHTMLAttributes, ReactNode } from 'react';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import type { Thread, ThreadGit } from '../types';
import type { RunnerSummary } from './runner-limits';
import { ThreadHeader } from './ThreadHeader';

let phone = false;

vi.mock('@/shell/sdk', () => ({
  usePhoneLayout: () => phone,
  useShortcut: () => undefined,
  useCurrentUser: () => ({ id: 'user-1' }),
}));
vi.mock('../hooks/use-info-panel', () => ({
  useInfoPanel: () => ({ open: false, toggle: () => undefined, close: () => undefined }),
}));
vi.mock('./ThreadMenu', () => ({ ThreadMenu: (): ReactNode => null }));
vi.mock('./StatusPill', () => ({ StatusPill: (): ReactNode => <span>Running</span> }));
/** The search a `Link` would navigate with, from a route whose search is this. */
const PREVIOUS_SEARCH = { mode: 'console', info: 1, owner: 'me', agent: ['codex'] };
vi.mock('@tanstack/react-router', () => ({
  Link: ({
    to,
    search,
    children,
    ...props
  }: AnchorHTMLAttributes<HTMLAnchorElement> & {
    to: string;
    search?: (previous: typeof PREVIOUS_SEARCH) => unknown;
  }) => (
    <a
      {...props}
      href={to}
      data-search={search ? JSON.stringify(search(PREVIOUS_SEARCH)) : undefined}
    >
      {children}
    </a>
  ),
}));

function thread(runner?: RunnerSummary, extra: Record<string, unknown> = {}): Thread {
  return {
    key: 'TH-1',
    title: 'Fix the importer',
    agent: 'claude',
    repos: [],
    pull_requests: [],
    ...(runner ? { runner } : {}),
    ...extra,
  } as unknown as Thread;
}

const render_ = (runner?: RunnerSummary) =>
  render(<ThreadHeader thread={thread(runner)} mode="chat" onModeChange={() => undefined} />);

const docker: RunnerSummary = { name: 'default', kind: 'docker', egress: 'open' };
const hostServer: RunnerSummary = {
  name: 'host-mac',
  kind: 'host',
  isolation: 'process',
  egress: 'open',
  runs_as: 'server-user',
};

describe('ThreadHeader runner chip', () => {
  beforeEach(() => {
    phone = false;
  });

  it('shows nothing when the thread has no runner', () => {
    render_();
    expect(screen.queryByRole('button', { name: /default/ })).toBeNull();
    expect(screen.queryByRole('note')).toBeNull();
  });

  it('shows the name and the number of limits, neutral for Docker, with no note', () => {
    render_(docker);
    const chip = screen.getByRole('button', { name: /default/ });
    expect(chip).toHaveTextContent('default');
    expect(chip).toHaveTextContent('1');
    expect(chip.className).toContain('text-fg-2');
    expect(chip.className).not.toContain('text-warn-ink');
    expect(screen.queryByRole('note')).toBeNull();
  });

  // OS5c-3 D2: no row under the
  // header; the chip's warning tone and its tooltip say it (ADR-0117 rule 2, amended).
  it('uses the warning tone and says it runs as the server user in its tooltip, with no row', () => {
    render_(hostServer);
    const chip = screen.getByRole('button', { name: /host-mac/ });
    expect(chip.className).toContain('text-warn-ink');
    expect(chip).toHaveAttribute('title', 'Runs as the server’s user with its files.');
    expect(screen.queryByRole('note')).toBeNull();
    expect(screen.queryByText('Runs as the server’s user with its files.')).toBeNull();
  });

  it('names the agent user in the tooltip', () => {
    render_({ ...hostServer, runs_as: 'ci-agent' });
    expect(screen.getByRole('button', { name: /host-mac/ })).toHaveAttribute(
      'title',
      'Runs as ci-agent, not as the server.',
    );
    expect(screen.queryByRole('note')).toBeNull();
  });

  it('keeps its usual tooltip on a runner without a note', () => {
    render_(docker);
    expect(screen.getByRole('button', { name: /default/ })).toHaveAttribute(
      'title',
      'Runner and its limits',
    );
  });

  it('lists the limits in the popover', async () => {
    render_(docker);
    await userEvent.click(screen.getByRole('button', { name: /default/ }));
    expect(await screen.findByText('No egress control')).toBeInTheDocument();
    expect(screen.getByText('Docker')).toBeInTheDocument();
  });

  it('hides the chip on a phone, and there is no note row there either', () => {
    phone = true;
    render_(hostServer);
    expect(screen.queryByRole('button', { name: /host-mac/ })).toBeNull();
    expect(screen.queryByRole('note')).toBeNull();
  });
});

describe('ThreadHeader console and Connect (LC1)', () => {
  beforeEach(() => {
    phone = false;
  });
  // The viewer's own live thread in console mode: only the runner changes between cases.
  const consoleHeader = (runner: RunnerSummary) =>
    render(
      <ThreadHeader
        thread={thread(runner, { owner_id: 'user-1', status: 'running' })}
        mode="console"
        onModeChange={() => undefined}
      />,
    );
  const thisMac: RunnerSummary = {
    name: 'this-mac',
    kind: 'host',
    console: 'tunnel',
    isolation: 'process',
    egress: 'open',
    runs_as: 'server-user',
  };

  it('shows Chat | Console and no Connect on a host runner (the owner’s own computer)', () => {
    consoleHeader(thisMac);
    const view = screen.getByRole('group', { name: 'View' });
    expect(within(view).getByRole('button', { name: /Console/ })).toHaveAttribute(
      'aria-pressed',
      'true',
    );
    expect(within(view).getByRole('button', { name: /Chat/ })).toBeInTheDocument();
    expect(screen.queryByRole('button', { name: /Connect/ })).toBeNull();
  });

  it('shows Connect beside Chat | Console on a Docker runner', () => {
    consoleHeader({ ...docker, console: 'tunnel' });
    expect(screen.getByRole('group', { name: 'View' })).toBeInTheDocument();
    expect(screen.getByRole('button', { name: /Connect/ })).toBeInTheDocument();
  });

  it('shows neither the switch nor Connect on a runner without a console', () => {
    consoleHeader({ ...docker, console: 'none' });
    expect(screen.queryByRole('group', { name: 'View' })).toBeNull();
    expect(screen.queryByRole('button', { name: /Connect/ })).toBeNull();
  });

  // OS5c-2: the server says whether the agent has a console on the thread's machine. Owner report
  // 2026-12-19: without one, the Console tab showed a terminal whose agent window had exited.
  it.each<[string, Thread['agent'], boolean | undefined, string | undefined, boolean]>([
    ['OpenCode on a machine that opens it', 'opencode', true, 'tunnel', true],
    ['OpenCode on a machine with older software', 'opencode', false, 'tunnel', false],
    ['OpenCode on a runner without a console', 'opencode', true, 'none', false],
    ['OpenCode from an older server', 'opencode', undefined, 'tunnel', false],
    ['Codex from an older server', 'codex', undefined, 'tunnel', true],
    ['Claude Code before the runner announced anything', 'claude', true, undefined, true],
  ])('%s', (_, agent, agentConsole, runnerConsole, shown) => {
    const runner: RunnerSummary = {
      ...docker,
      ...(runnerConsole === undefined ? {} : { console: runnerConsole }),
      ...(agentConsole === undefined ? {} : { agent_console: agentConsole }),
    };
    render(
      <ThreadHeader
        thread={thread(runner, { agent, owner_id: 'user-1', status: 'running' })}
        mode="console"
        onModeChange={() => undefined}
      />,
    );
    expect(screen.queryByRole('group', { name: 'View' }) !== null).toBe(shown);
    expect(screen.queryByRole('button', { name: /Connect/ }) !== null).toBe(shown);
  });
});

describe('ThreadHeader runner chip state (OV4e)', () => {
  beforeEach(() => {
    phone = false;
  });
  const at = (hh: number, mm: number): string => new Date(2026, 11, 2, hh, mm).toISOString();
  const withState = (facts: Record<string, unknown>): RunnerSummary => ({ ...docker, ...facts });
  const stateLine = async () => {
    await userEvent.click(screen.getByRole('button', { name: /default/ }));
    const popup = await screen.findByLabelText('Runner limits');
    return popup.querySelector('[data-slot="runner-state"]');
  };

  it.each([
    [{ state: 'online', running: 2, max_running: 4 }, 'Online · 2 of 4 running', 'online'],
    [{ state: 'full', running: 4, max_running: 4 }, 'Full (4/4)', 'full'],
    [{ state: 'offline', last_seen: at(14, 5) }, 'Offline · last seen 14:05', 'offline'],
    [
      { state: 'offline', starting_until: new Date(Date.now() + 870_000).toISOString() },
      'Starting, about 15 min',
      'offline',
    ],
    [{ state: 'never_seen' }, 'Never connected', 'never_seen'],
    [{ state: 'draining', running: 1 }, 'Draining', 'draining'],
    [{ state: 'disabled' }, 'Turned off', 'disabled'],
    [{ state: 'retired' }, 'Unpaired', 'retired'],
  ])('says %j in the popover and shows the dot', async (facts, words, state) => {
    render_(withState(facts));
    const dot = screen
      .getByRole('button', { name: /default/ })
      .querySelector('[data-slot="runner-dot"]');
    expect(dot).toHaveAttribute('data-state', state);
    const line = await stateLine();
    expect(line).toHaveTextContent(words);
  });

  it('shows no dot and no state line when the server sent no state', async () => {
    render_(docker);
    expect(
      screen.getByRole('button', { name: /default/ }).querySelector('[data-slot="runner-dot"]'),
    ).toBeNull();
    expect(await stateLine()).toBeNull();
  });

  it('shows the runner a queued thread waits for, from the queue line, without a kind or limits', async () => {
    render(
      <ThreadHeader
        thread={thread(undefined, {
          status: 'queued',
          queue_runner: { name: 'mac-mini', state: 'full', running: 2, max_running: 2 },
        })}
        mode="chat"
        onModeChange={() => undefined}
      />,
    );
    const chip = screen.getByRole('button', { name: /mac-mini/ });
    expect(chip.querySelector('[data-slot="runner-dot"]')).toHaveAttribute('data-state', 'full');
    await userEvent.click(chip);
    const popup = await screen.findByLabelText('Runner limits');
    expect(popup).toHaveTextContent('Full (2/2)');
    expect(popup).not.toHaveTextContent('No limits apply');
  });

  it('shows no chip for a queued thread whose queue line names no runner', () => {
    render(
      <ThreadHeader
        thread={thread(undefined, { status: 'queued', queue_runner: null })}
        mode="chat"
        onModeChange={() => undefined}
      />,
    );
    expect(screen.queryByTitle('Runner and its limits')).toBeNull();
  });
});

describe('ThreadHeader on a phone (mockup phone rules)', () => {
  const withGit = () =>
    thread(undefined, {
      repos: [{ repo: 'acme-app', branch: 'feat/qc-pr-comment' }],
      pull_requests: [
        {
          number: 412,
          state: 'open',
          status: 'open',
          url: 'https://github.example/acme/acme-app/pull/412',
        },
      ],
    });

  it('keeps one row: the title truncates, and the pill and the git chips are hidden', () => {
    phone = true;
    render(<ThreadHeader thread={withGit()} mode="chat" onModeChange={() => undefined} />);
    const header = screen.getByRole('banner');
    expect(header).toHaveClass('flex-nowrap');
    expect(screen.getByRole('heading', { name: 'Fix the importer' })).toHaveClass(
      'flex-1',
      'truncate',
    );
    expect(screen.queryByText('Running')).toBeNull();
    expect(screen.queryByRole('button', { name: /^Branch/ })).toBeNull();
    expect(screen.queryByRole('button', { name: /Pull request/ })).toBeNull();
  });

  it('goes back to the list with its filter', () => {
    phone = true;
    render(<ThreadHeader thread={withGit()} mode="chat" onModeChange={() => undefined} />);
    const back = screen.getByRole('link', { name: 'Back to threads' });
    expect(back).toHaveAttribute('href', '/threads');
    expect(JSON.parse(back.getAttribute('data-search') ?? 'null')).toEqual({
      owner: 'me',
      agent: ['codex'],
    });
  });

  it('shows the pill and the git chips on a desktop', () => {
    phone = false;
    render(<ThreadHeader thread={withGit()} mode="chat" onModeChange={() => undefined} />);
    expect(screen.getByText('Running')).toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Branch feat/qc-pr-comment' })).toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Pull request #412: Open' })).toBeInTheDocument();
    // THR-FR-173: one row at 1240 px and wider.
    expect(screen.getByRole('banner')).toHaveClass('flex-wrap', 'min-[1240px]:flex-nowrap');
  });
});

describe('ThreadHeader changes chip (TC8)', () => {
  beforeEach(() => {
    phone = false;
  });
  const git = (files_changed: number): ThreadGit => ({
    repos: [
      {
        repo: 'acme-app',
        branch: 'feat/qc-pr-comment',
        ahead: 1,
        files_changed,
        additions: files_changed === 0 ? 0 : 103,
        deletions: files_changed === 0 ? 0 : 9,
        files:
          files_changed === 0
            ? []
            : [
                {
                  path: 'internal/gate/comment.go',
                  additions: 62,
                  deletions: 9,
                  status: 'modified',
                },
                {
                  path: 'internal/gate/comment_test.go',
                  additions: 41,
                  deletions: 0,
                  status: 'added',
                },
              ],
        more: 0,
      },
    ],
    reported_at: '2026-12-04T10:00:00.000Z',
  });
  const withChanges = (value: ThreadGit | null) =>
    thread(undefined, {
      repos: [{ repo: 'acme-app', branch: 'feat/qc-pr-comment' }],
      pull_requests: [
        {
          number: 412,
          state: 'open',
          status: 'open',
          url: 'https://github.example/acme/acme-app/pull/412',
        },
      ],
      git: value,
    });
  const show = (value: ThreadGit | null) =>
    render(
      <QueryClientProvider client={new QueryClient()}>
        <ThreadHeader thread={withChanges(value)} mode="chat" onModeChange={() => undefined} />
      </QueryClientProvider>,
    );

  it('shows the uncommitted changes after the pull request chip (mockup order)', () => {
    show(git(2));
    const chip = screen.getByTitle('Uncommitted changes');
    expect(chip).toHaveTextContent('2 files+103−9');
    const pr = screen.getByRole('button', { name: 'Pull request #412: Open' });
    expect(pr.compareDocumentPosition(chip) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
  });

  it('shows no changes chip on a clean tree or without a report', () => {
    show(git(0));
    expect(screen.queryByTitle('Uncommitted changes')).toBeNull();
    show(null);
    expect(screen.queryByTitle('Uncommitted changes')).toBeNull();
  });

  it('renders without a query client when the tree is clean', () => {
    render(
      <ThreadHeader thread={withChanges(git(0))} mode="chat" onModeChange={() => undefined} />,
    );
    expect(screen.getByRole('heading', { name: 'Fix the importer' })).toBeInTheDocument();
  });

  it('hides the changes chip on a phone, with the other git chips', () => {
    phone = true;
    show(git(2));
    expect(screen.queryByTitle('Uncommitted changes')).toBeNull();
  });
});

describe('ThreadHeader PR chip (TC9a)', () => {
  beforeEach(() => {
    phone = false;
  });

  const pr = (number: number, state: string, extra: Record<string, unknown> = {}) => ({
    id: `0190c000-0000-7000-8000-${String(number).padStart(12, '0')}`,
    repo: 'acme-app',
    number,
    url: `https://github.example/acme/acme-app/pull/${String(number)}`,
    head_branch: 'feat/qc-pr-comment',
    state,
    draft: false,
    status: extra['draft'] ? 'draft' : state,
    checks: { total: 0, failed: 0, pending: 0 },
    ...extra,
  });
  const header = (...pullRequests: ReturnType<typeof pr>[]) =>
    render(
      <ThreadHeader
        thread={thread(undefined, {
          repos: [{ repo: 'acme-app', branch: 'feat/qc-pr-comment', base_branch: 'main' }],
          pull_requests: pullRequests,
        })}
        mode="chat"
        onModeChange={() => undefined}
      />,
    );

  it.each([
    ['Draft', pr(412, 'open', { draft: true })],
    ['Open', pr(412, 'open')],
    ['Merged', pr(412, 'merged')],
    ['Closed', pr(412, 'closed')],
  ])('names the %s state on the chip, which opens a popover', (label, one) => {
    header(one);
    const chip = screen.getByRole('button', { name: `Pull request #412: ${label}` });
    expect(chip).toHaveTextContent('#412');
    expect(chip).toHaveAttribute('aria-haspopup', 'dialog');
    expect(screen.queryByRole('link', { name: /Pull request/ })).toBeNull();
  });

  it('shows no chip without pull requests', () => {
    header();
    expect(screen.queryByRole('button', { name: /Pull request/ })).toBeNull();
  });

  it('shows the open pull request before a newer merged one, and lists both in the popover', async () => {
    header(pr(412, 'open'), pr(430, 'merged'));
    const chip = screen.getByRole('button', { name: 'Pull request #412: Open' });
    await userEvent.click(chip);
    const dialog = await screen.findByRole('dialog', { name: 'Pull requests' });
    const entries = within(dialog).getAllByRole('region');
    expect(entries.map((entry) => entry.getAttribute('aria-label'))).toEqual([
      'Pull request #412',
      'Pull request #430',
    ]);
    expect(within(entries[1] as HTMLElement).getByText('Merged')).toBeInTheDocument();
    expect(
      within(dialog)
        .getAllByRole('link', { name: 'Open on GitHub' })
        .map((link) => link.getAttribute('href')),
    ).toEqual([
      'https://github.example/acme/acme-app/pull/412',
      'https://github.example/acme/acme-app/pull/430',
    ]);
    expect(within(dialog).getAllByText('feat/qc-pr-comment → main')).toHaveLength(2);
  });
});
