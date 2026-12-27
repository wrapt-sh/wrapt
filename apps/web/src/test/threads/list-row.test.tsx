import { act, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { describe, expect, it } from 'vitest';
import { commitChange } from '@/mocks/realtime';
import { mockThreads, type ThreadRecord } from '@/mocks/threads';
import { open, setupThreadsWorld, startRealtime } from './harness';

/** "HH:MM" in the reader's time zone (the test may not import a module's code). */
const clockTime = (iso: string): string => {
  const d = new Date(iso);
  return `${String(d.getHours()).padStart(2, '0')}:${String(d.getMinutes()).padStart(2, '0')}`;
};

/*
 * The list row's selected look and the Info panel across row clicks (review F3-2, F3-3). The
 * mockup's `.li.on` is the `--selected` tint with a transparent left border (styles.css 925-926).
 */
setupThreadsWorld();

const list = () => screen.findByRole('navigation', { name: 'Threads' });

describe('the open thread row (F3-2)', () => {
  it('uses the selected tint and no accent bar or hairlines, like the mockup', async () => {
    await open('/threads/TH-1');
    const row = await within(await list()).findByRole('link', { current: 'page' });
    // The tint is on the row's wrapper (it covers the nested subagent rows' toggle, TC7).
    const wrap = row.closest('[data-slot="thread-row"]');
    expect(wrap).toHaveClass('bg-selected');
    expect(row.className).not.toContain('border-l-accent');
    expect(wrap?.className).not.toContain('bg-surface');
    expect(wrap?.className).not.toContain('shadow');
  });
});

describe('the Info panel and the list (F3-3)', () => {
  it('stays open when another thread is chosen', async () => {
    const user = userEvent.setup();
    const { router } = await open('/threads/TH-1?info=1');
    await screen.findByRole('complementary', { name: 'Thread info' });
    const links = await within(await list()).findAllByRole('link');
    const other = links.find((link) => link.getAttribute('href')?.startsWith('/threads/TH-2'));
    if (!other) throw new Error('no TH-2 row');
    await user.click(other);
    await waitFor(() => {
      expect(router.state.location.pathname).toBe('/threads/TH-2');
    });
    expect(router.state.location.search).toMatchObject({ info: 1 });
    expect(await screen.findByRole('complementary', { name: 'Thread info' })).toBeVisible();
  });
});

const record = (key: string): ThreadRecord => {
  const rec = mockThreads.threads.get(key);
  if (!rec) throw new Error(`fixture ${key}`);
  return rec;
};
const pendingApproval = (id: string): ThreadRecord['approvals'][number] => ({
  id,
  kind: 'tool',
  status: 'pending',
  request: {},
  requested_at: new Date().toISOString(),
  tool: 'Bash',
});
const rowNamed = async (title: RegExp) =>
  within(await within(await list()).findByRole('group', { name: 'Threads' })).findByRole('link', {
    name: title,
  });

describe('one row per thread, with the status glyph of the table (threads-composer D3)', () => {
  it('draws one row per open thread', async () => {
    await open('/threads/TH-1');
    const group = await within(await list()).findByRole('group', { name: 'Threads' });
    expect(within(group).getAllByRole('link')).toHaveLength(7);
  });

  const resumes = new Date(2026, 9, 25, 14, 5).toISOString();
  const cases: [string, (rec: ThreadRecord) => void, 'working' | 'waiting' | 'idle', string][] = [
    [
      'running with a pending approval',
      (rec) => {
        rec.approvals.push(pendingApproval('ap-1'));
      },
      'waiting',
      'Waiting for you',
    ],
    [
      'queued with a pending approval',
      (rec) => {
        rec.thread.status = 'queued';
        rec.approvals.push(pendingApproval('ap-1'));
      },
      'waiting',
      'Waiting for you',
    ],
    [
      'idle, approval timed out',
      (rec) => {
        rec.thread.status = 'idle';
        rec.thread.waiting_reason = 'approval';
      },
      'waiting',
      'Waiting for you',
    ],
    [
      'running, waiting for capacity',
      (rec) => {
        rec.thread.waiting_reason = 'capacity';
        rec.thread.capacity_resumes_at = resumes;
      },
      'idle',
      `Waiting for capacity; resumes at ${clockTime(resumes)}`,
    ],
    ['running', () => undefined, 'working', 'Working'],
    [
      'provisioning',
      (rec) => {
        rec.thread.status = 'provisioning';
      },
      'working',
      'Starting',
    ],
    [
      'resuming',
      (rec) => {
        rec.thread.status = 'resuming';
      },
      'working',
      'Starting',
    ],
    [
      'queued',
      (rec) => {
        rec.thread.status = 'queued';
      },
      'idle',
      'Queued',
    ],
    [
      'idle, waiting for a reply',
      (rec) => {
        rec.thread.status = 'idle';
        rec.thread.waiting_reason = 'reply';
      },
      'idle',
      'Idle',
    ],
    [
      'idle, waiting for capacity',
      (rec) => {
        rec.thread.status = 'idle';
        rec.thread.waiting_reason = 'capacity';
        rec.thread.capacity_resumes_at = resumes;
      },
      'idle',
      `Waiting for capacity; resumes at ${clockTime(resumes)}`,
    ],
    [
      'suspended',
      (rec) => {
        rec.thread.status = 'suspended';
      },
      'idle',
      'Suspended',
    ],
  ];

  it.each(cases)('%s', async (_name, patch, glyph, tip) => {
    // TH-2 has no subagents: a waiting subagent would mark its row waiting by itself.
    const rec = record('TH-2');
    rec.thread.status = 'running';
    rec.thread.waiting_reason = null;
    patch(rec);
    await open('/threads/TH-1');
    const row = within(await rowNamed(/Interim read/));
    const slot = row.getByRole('img', { name: tip });
    expect(slot).toHaveAttribute('data-glyph', glyph);
    expect(slot).toHaveAttribute('title', tip);
  });

  it('shows the starter by name, never by id', async () => {
    await open('/threads/TH-1');
    const row = await rowNamed(/Interim read/);
    expect(await within(row).findByTitle('Tom Becker')).toBeVisible();
    expect(row.textContent).not.toMatch(/[0-9a-f]{8}-[0-9a-f]{4}/);
    expect(row.innerHTML).not.toContain(record('TH-2').thread.owner_id);
  });

  it('turns a row to Waiting for you when an approval event arrives', async () => {
    startRealtime();
    record('TH-2').thread.status = 'running';
    await open('/threads/TH-1');
    const before = within(await rowNamed(/Interim read/));
    expect(before.getByRole('img', { name: 'Working' })).toBeVisible();
    const rec = record('TH-2');
    rec.approvals.push(pendingApproval('ap-live'));
    rec.thread.version += 1;
    act(() => {
      commitChange(['collection:threads', 'entity:TH-2'], {
        ref: 'TH-2',
        event_type: 'threads.approval.requested',
        op: 'updated',
        version: rec.thread.version,
      });
    });
    await waitFor(async () => {
      expect(
        within(await rowNamed(/Interim read/)).getByRole('img', { name: 'Waiting for you' }),
      ).toBeVisible();
    });
    expect(await rowNamed(/Interim read/)).toHaveAttribute('data-state', 'waiting');
    // The answer takes it back.
    rec.approvals[rec.approvals.length - 1] = { ...pendingApproval('ap-live'), status: 'resolved' };
    rec.thread.version += 1;
    act(() => {
      commitChange(['collection:threads', 'entity:TH-2'], {
        ref: 'TH-2',
        event_type: 'threads.approval.resolved',
        op: 'updated',
        version: rec.thread.version,
      });
    });
    await waitFor(async () => {
      expect(
        within(await rowNamed(/Interim read/)).getByRole('img', { name: 'Working' }),
      ).toBeVisible();
    });
  });
});
