import { act, cleanup, render, screen, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import type { AnchorHTMLAttributes, ReactNode } from 'react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import type { SubagentView, ThreadSummary } from '../types';
import { ThreadRow } from './ThreadRow';

/*
 * A thread's subagents in the list (TC7, mockup `thRowHTML`): nested under the row, folded once
 * the thread is done, and a waiting one makes its thread wait.
 */

const navigate = vi.hoisted(() => vi.fn());
vi.mock('@/shell/sdk', () => ({ PersonAvatar: (): ReactNode => null }));
vi.mock('@tanstack/react-router', () => ({
  useNavigate: () => navigate,
  Link: ({
    to,
    params,
    // eslint-disable-next-line @typescript-eslint/no-unused-vars
    search: _search,
    children,
    ...props
  }: AnchorHTMLAttributes<HTMLAnchorElement> & {
    to: string;
    params?: { key: string };
    search?: unknown;
  }) => (
    <a {...props} href={to.replace('$key', params?.key ?? '')}>
      {children}
    </a>
  ),
}));

afterEach(() => {
  cleanup();
  navigate.mockClear();
});

let serial = 0;
const sub = (status: SubagentView['status'], title: string, started = '12:31'): SubagentView => {
  serial += 1;
  return {
    id: `toolu_${String(serial)}`,
    kind: 'Explore',
    title,
    status,
    started_at: `2026-10-20T${started}:00.000Z`,
    finished_at: status === 'running' || status === 'waiting' ? null : '2026-10-20T12:32:00.000Z',
  };
};

/** A thread with its own key, so a fold choice never leaks between tests. */
function thread(
  status: ThreadSummary['status'],
  subagents: SubagentView[],
  extra: Partial<ThreadSummary> = {},
): ThreadSummary {
  serial += 1;
  return {
    id: `0190b000-0000-7000-8000-${String(serial).padStart(12, '0')}`,
    key: `TH-${String(serial)}`,
    version: 1,
    kind: 'interactive',
    title: 'Quality Check: failing tests in PR comment',
    status,
    pill: status === 'done' ? 'done' : 'running',
    pending_approvals: 0,
    waiting_reason: null,
    queue_position: null,
    queue_estimate: null,
    agent: 'claude',
    owner_id: '0190a000-0000-7000-8000-000000000001',
    task: null,
    loop_run: null,
    capacity_resumes_at: null,
    bucket_label: 'claude-pool-02',
    result: null,
    failure: null,
    created_at: '2026-10-20T12:28:00.000Z',
    updated_at: '2026-10-20T13:07:00.000Z',
    finished_at: status === 'done' ? '2026-10-20T13:30:00.000Z' : null,
    subagents,
    subagent_count: subagents.length,
    ...extra,
  };
}

const rowLink = () => screen.getByRole('link', { name: /Quality Check/ });
const group = () => screen.queryByRole('group', { name: /^Subagents of / });
const glyph = () => rowLink().querySelector('[data-slot="thread-glyph"]');

describe('nesting', () => {
  it('puts the subagents under their thread, oldest first, by title and never by id', () => {
    const a = sub('done', 'Find the gate comment renderer and its tests', '12:31');
    const b = sub('running', 'Write golden tests for the 15-row cap', '13:07');
    render(<ThreadRow thread={thread('running', [b, a])} selected={false} />);
    const rows = within(group() as HTMLElement).getAllByRole('button');
    expect(rows.map((r) => r.textContent)).toEqual([
      expect.stringContaining('Find the gate comment renderer'),
      expect.stringContaining('Write golden tests'),
    ]);
    expect(group()?.textContent).not.toContain('toolu_');
    // While they show, the title has no count after it.
    expect(within(rowLink()).queryByTitle('2 subagents')).toBeNull();
  });

  it('draws no group, chevron or count for a thread without subagents', () => {
    render(<ThreadRow thread={thread('running', [])} selected={false} />);
    expect(group()).toBeNull();
    expect(screen.queryByRole('button', { name: /subagents/ })).toBeNull();
  });
});

describe('folding', () => {
  it('folds a done thread’s subagents behind the count, and the chevron shows them', async () => {
    const t = thread('done', [sub('done', 'Read the Meet join flow'), sub('done', 'Run e2e')]);
    render(<ThreadRow thread={t} selected={false} />);
    expect(group()).toBeNull();
    expect(within(rowLink()).getByTitle('2 subagents').textContent).toBe('2');
    const chevron = screen.getByRole('button', { name: 'Show 2 subagents' });
    expect(chevron.getAttribute('aria-expanded')).toBe('false');

    await userEvent.click(chevron);
    expect(group()).not.toBeNull();
    expect(within(rowLink()).queryByTitle('2 subagents')).toBeNull();
    expect(screen.getByRole('button', { name: 'Hide 2 subagents' })).toBeTruthy();
  });

  it('shows a running thread’s subagents, and folds them on request', async () => {
    render(<ThreadRow thread={thread('running', [sub('running', 'Explore')])} selected={false} />);
    expect(group()).not.toBeNull();
    await userEvent.click(screen.getByRole('button', { name: 'Hide 1 subagents' }));
    expect(group()).toBeNull();
  });
});

describe('a waiting subagent', () => {
  it('makes its thread wait: the glyph and the bold title', () => {
    const t = thread('running', [sub('waiting', 'Run the recorder e2e suite on staging')], {
      pending_approvals: 1,
      pill: 'waiting_for_you',
    });
    render(<ThreadRow thread={t} selected={false} />);
    expect(glyph()?.getAttribute('data-glyph')).toBe('waiting');
    expect(rowLink().getAttribute('data-state')).toBe('waiting');
    const waitingRow = within(group() as HTMLElement).getByRole('button');
    expect(waitingRow.getAttribute('data-waiting')).toBe('true');
    expect(within(waitingRow).getByRole('img').getAttribute('aria-label')).toBe(
      'Waiting for your approval',
    );
  });

  it('marks the thread from the subagent alone, before its pending count arrives', () => {
    render(<ThreadRow thread={thread('running', [sub('waiting', 'Run e2e')])} selected={false} />);
    expect(glyph()?.getAttribute('data-glyph')).toBe('waiting');
  });

  it('leaves a working thread working when no subagent waits', () => {
    render(<ThreadRow thread={thread('running', [sub('running', 'Explore')])} selected={false} />);
    expect(glyph()?.getAttribute('data-glyph')).toBe('working');
  });
});

describe('opening a subagent', () => {
  it('marks the open subagent instead of its thread', () => {
    const open = sub('running', 'Write golden tests for the 15-row cap');
    const t = thread('running', [sub('done', 'Find the renderer'), open]);
    const { rerender } = render(<ThreadRow thread={t} selected />);
    expect(rowLink().getAttribute('aria-current')).toBe('page');

    rerender(<ThreadRow thread={t} selected activeSubagent={open.id} />);
    expect(rowLink().getAttribute('aria-current')).toBeNull();
    const current = within(group() as HTMLElement).getByRole('button', { current: 'page' });
    expect(current.textContent).toContain('Write golden tests');
  });

  it('navigates to the subagent view with the screen-wide search kept', async () => {
    const target = sub('done', 'Find the renderer');
    const t = thread('running', [target]);
    render(<ThreadRow thread={t} selected={false} />);
    await userEvent.click(within(group() as HTMLElement).getByRole('button'));
    expect(navigate).toHaveBeenCalledTimes(1);
    const call = navigate.mock.calls[0]?.[0] as {
      to: string;
      params: { key: string };
      search: (previous: Record<string, unknown>) => Record<string, unknown>;
    };
    expect(call.to).toBe('/threads/$key');
    expect(call.params.key).toBe(t.key);
    expect(call.search({ mode: 'console', owner: 'me', new: 1, task: 'T-1' })).toEqual({
      mode: 'console',
      info: undefined,
      owner: 'me',
      agent: undefined,
      subagent: target.id,
    });
  });

  it('shows a done thread’s subagents when one of them is open from a link', () => {
    const target = sub('done', 'Read the Meet join flow');
    const t = thread('done', [target]);
    render(<ThreadRow thread={t} selected activeSubagent={target.id} />);
    expect(group()).not.toBeNull();
    const current = within(group() as HTMLElement).getByRole('button', { current: 'page' });
    expect(current.textContent).toContain('Read the Meet join flow');
  });

  it('unfolds a done thread when one of its subagents is opened from elsewhere', async () => {
    const target = sub('done', 'Read the Meet join flow');
    const t = thread('done', [target]);
    const { rerender } = render(<ThreadRow thread={t} selected={false} />);
    expect(group()).toBeNull();
    // The chat's subagent card opens it through the same route helper.
    const { unfoldSubagents } = await import('./subagent-state');
    act(() => {
      unfoldSubagents(t.key);
    });
    rerender(<ThreadRow thread={t} selected activeSubagent={target.id} />);
    expect(group()).not.toBeNull();
  });
});
