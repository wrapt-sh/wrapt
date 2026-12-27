import { cleanup, render, screen, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { useState } from 'react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import type { SubagentView, ThreadSummary } from '../types';
import { SubagentCount, SubagentFoldToggle, SubagentRows } from './SubagentRows';
import { hasWaitingSubagent } from './subagent-state';

/*
 * The subagents under a thread in the list (TC7, mockup `.th-subs`): nested rows, the fold
 * chevron with its count, the waiting style and the opening of one. TC2 wires them into the row.
 */

afterEach(cleanup);

const sub = (
  id: string,
  title: string,
  status: SubagentView['status'],
  at: string,
): SubagentView => ({
  id,
  kind: 'Explore',
  title,
  status,
  started_at: `2026-12-04T10:${at}:00.000Z`,
  ...(status === 'running' || status === 'waiting'
    ? {}
    : { finished_at: '2026-12-04T11:00:00.000Z' }),
});

const thread = (
  key: string,
  status: ThreadSummary['status'],
  subagents: SubagentView[],
  count?: number,
) =>
  ({
    key,
    title: 'Review the gate renderer',
    status,
    subagents,
    ...(count === undefined ? {} : { subagent_count: count }),
  }) as ThreadSummary;

/** The list row's share: the count, the chevron and the group. */
function Row({
  thread: t,
  activeId,
  onOpen = () => undefined,
}: {
  thread: ThreadSummary;
  activeId?: string;
  onOpen?: (id: string) => void;
}) {
  return (
    <div>
      <SubagentCount thread={t} />
      <SubagentFoldToggle thread={t} />
      <SubagentRows thread={t} {...(activeId ? { activeId } : {})} onOpen={onOpen} />
    </div>
  );
}

describe('nesting', () => {
  it('shows one row per subagent under the thread, by start time, with titles and no ids', () => {
    const t = thread('TH-101', 'running', [
      sub('toolu_zzz', 'Later one', 'running', '30'),
      sub('toolu_aaa', 'Earlier one', 'done', '05'),
    ]);
    render(<Row thread={t} />);
    const group = screen.getByRole('group', { name: 'Subagents of Review the gate renderer' });
    const rows = within(group).getAllByRole('button');
    expect(rows.map((r) => r.textContent)).toEqual(['Earlier one', 'Later one']);
    expect(document.body.textContent).not.toMatch(/toolu_/);
  });

  it('has no group, count or chevron for a thread without subagents', () => {
    render(<Row thread={thread('TH-102', 'running', [])} />);
    expect(screen.queryByRole('group')).toBeNull();
    expect(screen.queryByRole('button')).toBeNull();
  });
});

describe('folding', () => {
  it('hides and shows them with the chevron', async () => {
    const user = userEvent.setup();
    const t = thread('TH-103', 'running', [
      sub('a', 'One', 'done', '01'),
      sub('b', 'Two', 'running', '02'),
    ]);
    render(<Row thread={t} />);
    const toggle = screen.getByRole('button', { name: 'Hide 2 subagents' });
    expect(toggle).toHaveAttribute('aria-expanded', 'true');
    await user.click(toggle);
    expect(screen.queryByRole('group')).toBeNull();
    expect(screen.getByRole('button', { name: 'Show 2 subagents' })).toHaveAttribute(
      'aria-expanded',
      'false',
    );
    await user.click(screen.getByRole('button', { name: 'Show 2 subagents' }));
    expect(screen.getByRole('group')).toBeVisible();
  });

  it('is folded by default for a done or a failed thread, with the count badge', async () => {
    const user = userEvent.setup();
    for (const [key, status] of [
      ['TH-104', 'done'],
      ['TH-105', 'failed'],
    ] as const) {
      const t = thread(key, status, [sub('a', 'One', 'done', '01'), sub('b', 'Two', 'done', '02')]);
      const view = render(<Row thread={t} />);
      expect(screen.queryByRole('group')).toBeNull();
      expect(screen.getByTitle('2 subagents')).toHaveTextContent('2');
      await user.click(screen.getByRole('button', { name: 'Show 2 subagents' }));
      expect(screen.getByRole('group')).toBeVisible();
      expect(screen.queryByTitle('2 subagents')).toBeNull();
      view.unmount();
    }
  });

  it('keeps a person’s choice per thread for the session', async () => {
    const user = userEvent.setup();
    const t = thread('TH-106', 'running', [sub('a', 'One', 'done', '01')]);
    const first = render(<Row thread={t} />);
    await user.click(screen.getByRole('button', { name: 'Hide 1 subagents' }));
    first.unmount();
    render(<Row thread={t} />);
    expect(screen.queryByRole('group')).toBeNull();
    // The choice follows the thread, not a status change.
    cleanup();
    render(<Row thread={{ ...t, status: 'done' }} />);
    expect(screen.queryByRole('group')).toBeNull();
  });

  it('keeps the chevron and the group in step when both are drawn', async () => {
    const user = userEvent.setup();
    function Both() {
      const [t] = useState(thread('TH-107', 'running', [sub('a', 'One', 'done', '01')]));
      return <Row thread={t} />;
    }
    render(<Both />);
    await user.click(screen.getByRole('button', { name: /Hide/ }));
    expect(screen.queryByRole('group')).toBeNull();
  });

  it('counts with subagent_count when the list is capped', () => {
    const t = thread('TH-108', 'done', [sub('a', 'One', 'done', '01')], 31);
    render(<Row thread={t} />);
    expect(screen.getByTitle('31 subagents')).toHaveTextContent('31');
    expect(screen.getByRole('button', { name: 'Show 31 subagents' })).toBeVisible();
  });
});

describe('a waiting subagent', () => {
  it('has the waiting style and tooltip, and marks its thread', () => {
    const t = thread('TH-109', 'running', [
      sub('a', 'Quiet one', 'running', '01'),
      sub('b', 'Asking one', 'waiting', '02'),
    ]);
    expect(hasWaitingSubagent(t)).toBe(true);
    render(<Row thread={t} />);
    const asking = screen.getByRole('button', { name: /Asking one/ });
    expect(asking).toHaveAttribute('data-waiting', 'true');
    expect(within(asking).getByRole('img', { name: 'Waiting for your approval' })).toHaveAttribute(
      'title',
      'Waiting for your approval',
    );
    const quiet = screen.getByRole('button', { name: /Quiet one/ });
    expect(quiet).not.toHaveAttribute('data-waiting');
    expect(within(quiet).getByRole('img', { name: 'Working' })).toBeVisible();
  });

  it('is false without a waiting subagent', () => {
    expect(hasWaitingSubagent(thread('TH-110', 'running', [sub('a', 'One', 'done', '01')]))).toBe(
      false,
    );
    expect(hasWaitingSubagent({})).toBe(false);
  });

  it('tells done, failed and stopped apart by tooltip', () => {
    const t = thread('TH-112', 'running', [
      sub('a', 'A', 'done', '01'),
      sub('b', 'B', 'failed', '02'),
      sub('c', 'C', 'stopped', '03'),
    ]);
    render(<Row thread={t} />);
    for (const tip of ['Done', 'Failed', 'Stopped'])
      expect(screen.getByRole('img', { name: tip })).toBeVisible();
  });
});

describe('opening', () => {
  it('gives the id to onOpen and marks the active row', async () => {
    const user = userEvent.setup();
    const onOpen = vi.fn();
    const t = thread('TH-113', 'running', [
      sub('toolu_1', 'One', 'done', '01'),
      sub('toolu_2', 'Two', 'done', '02'),
    ]);
    render(<Row thread={t} activeId="toolu_2" onOpen={onOpen} />);
    await user.click(screen.getByRole('button', { name: /One/ }));
    expect(onOpen).toHaveBeenCalledWith('toolu_1');
    expect(screen.getByRole('button', { name: /Two/ })).toHaveAttribute('aria-current', 'page');
    expect(screen.getByRole('button', { name: /One/ })).not.toHaveAttribute('aria-current');
  });
});
