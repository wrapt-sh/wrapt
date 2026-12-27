import { act, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { describe, expect, it } from 'vitest';
import { mockLoops, type OutputRecord, type RunRecord } from '@/mocks/loops';
import { commitChange, subIdsFor } from '@/mocks/realtime';
import { open, server, setupLoopsWorld, startLoopsRealtime, writesTo } from './harness';

setupLoopsWorld();

const record = (key: string) => {
  const found = mockLoops.loops.get(key);
  if (!found) throw new Error(`no fixture ${key}`);
  return found;
};
const runOf = (key: string, number: number) => {
  const found = record(key).runs.find((r) => r.number === number);
  if (!found) throw new Error(`no run ${key}/${String(number)}`);
  return found;
};

/** A copy of the loop's newest run under a new number, with these changes. */
function addRun(key: string, number: number, changes: Partial<RunRecord> = {}): RunRecord {
  const loop = record(key);
  const base = loop.runs.at(-1);
  if (!base) throw new Error('no run');
  const run: RunRecord = {
    ...structuredClone(base),
    id: `0198f0c0-6100-7000-8000-${String(number).padStart(12, '0')}`,
    number,
    ...changes,
  };
  loop.runs.push(run);
  loop.nextRun = Math.max(loop.nextRun, number + 1);
  return run;
}

const output = (changes: Partial<OutputRecord>): OutputRecord => ({
  id: '0198f0c0-5100-7000-8000-000000000001',
  kind: 'entity_create',
  tool: 'notes.create',
  target_ref: null,
  proposal_ref: null,
  confidence: null,
  state: 'test',
  preview: null,
  created_at: '2026-10-20T09:00:00Z',
  ...changes,
});

const heading = (name: string | RegExp) => screen.findByRole('heading', { level: 2, name });

/** The GET requests the mock server saw. */
function watchGets(): () => string[] {
  const seen: string[] = [];
  server.events.on('request:start', ({ request }) => {
    if (request.method === 'GET') {
      const url = new URL(request.url);
      seen.push(url.pathname + url.search);
    }
  });
  return () => seen;
}

describe('the run page: header and facts (D12)', () => {
  it('shows the run, its status, how it started, the version and a way back', async () => {
    await open('/loops/L-1/runs/11');
    await heading('Run 11');
    const header = await screen.findByRole('group', { name: 'Run header' });
    expect(within(header).getByText('L-1/run-11')).toBeInTheDocument();
    expect(within(header).getByText('Failed')).toBeInTheDocument();
    // The fixture's runs are dated relative to today, so the expected stamp comes from the run.
    const at = new Date(runOf('L-1', 11).queued_at);
    const pad = (n: number) => String(n).padStart(2, '0');
    const month = at.toLocaleString('en-US', { month: 'short' });
    const scheduled = `Scheduled for ${month} ${String(at.getDate())} ${pad(at.getHours())}:${pad(at.getMinutes())}`;
    expect(within(header).getByText(scheduled)).toBeInTheDocument();
    expect(within(header).getByText('v1')).toBeInTheDocument();
    expect(within(header).queryByText('Test run')).toBeNull();
    const back = screen.getByRole('link', { name: 'Back to Enrich new CRM companies' });
    expect(back).toHaveAttribute('href', '/loops/L-1');
  });

  it('keeps the list beside it, with the loop selected', async () => {
    await open('/loops/L-1/runs/11');
    const nav = await screen.findByRole('navigation', { name: 'Loops' });
    const row = await within(nav).findByRole('link', { name: /Enrich new CRM companies/ });
    expect(row).toHaveAttribute('aria-current', 'page');
  });

  it('shows the counters, the times, the tokens and the error in words', async () => {
    await open('/loops/L-1/runs/11');
    const facts = await screen.findByRole('group', { name: 'Run facts' });
    const term = (name: string) => {
      const dt = within(facts).getByText(name, { selector: 'dt' });
      return dt.nextElementSibling as HTMLElement;
    };
    expect(term('Tool calls')).toHaveTextContent('2');
    expect(term('Attempt')).toHaveTextContent('1');
    expect(term('Writes')).toHaveTextContent('0');
    expect(term('Proposals')).toHaveTextContent('0');
    expect(term('Task suggestions')).toHaveTextContent('0');
    expect(term('Turns')).toHaveTextContent('6');
    expect(term('Took')).toHaveTextContent('0m 48s');
    expect(term('Tokens')).toHaveTextContent('1k');
    expect(term('Queued')).toHaveTextContent(/^[A-Z][a-z]{2} \d+ \d\d:\d\d$/);
    expect(term('Error')).toHaveTextContent('The run stopped on an error');
    expect(term('Error')).toHaveTextContent(
      'The agent hit a rate limit mid-run and could not be resumed.',
    );
  });

  it('shows the thread of a run on a machine as a chip', async () => {
    runOf('L-2', record('L-2').runs.at(-1)?.number ?? 1).thread_ref = 'TH-2';
    const number = record('L-2').runs.at(-1)?.number ?? 1;
    await open(`/loops/L-2/runs/${String(number)}`);
    const facts = await screen.findByRole('group', { name: 'Run facts' });
    const link = await within(facts).findByRole('link', { name: /TH-2|Thread|Console/ });
    expect(link.getAttribute('href')).toContain('TH-2');
  });

  it('says a run was skipped, and why', async () => {
    addRun('L-2', 60, {
      status: 'skipped',
      skip_reason: 'skip_if_running',
      started_at: null,
      finished_at: null,
      events: [],
    });
    await open('/loops/L-2/runs/60');
    const facts = await screen.findByRole('group', { name: 'Run facts' });
    expect(within(facts).getByText('A run was already in progress')).toBeInTheDocument();
    expect(
      within(facts).getByText('Took', { selector: 'dt' }).nextElementSibling,
    ).toHaveTextContent('–');
  });

  it('says a run does not exist', async () => {
    await open('/loops/L-2/runs/999');
    expect(
      await screen.findByText('This run does not exist, or you cannot see it.'),
    ).toBeInTheDocument();
  });

  it('follows /r/L-3/run-42 to the run page', async () => {
    addRun('L-3', 42);
    const { router } = await open('/r/L-3/run-42');
    await heading('Run 42');
    expect(router.state.location.pathname).toBe('/loops/L-3/runs/42');
  });
});

describe('the run page: summary and outputs (D12)', () => {
  it('shows the summary with its refs as chips', async () => {
    await open('/loops/L-1/runs/14');
    const summary = await screen.findByRole('region', { name: 'Summary' });
    expect(await within(summary).findByText('Kestrel Robotics')).toBeInTheDocument();
    expect(summary).toHaveTextContent('4 fields written, 1 waiting for review');
    expect(summary.textContent).not.toContain('[[');
  });

  it('lists the outputs with kind, target, state, confidence and the proposal', async () => {
    await open('/loops/L-1/runs/14');
    const table = await screen.findByRole('table', { name: 'Outputs' });
    for (const head of ['Kind', 'Target', 'State', 'Confidence', 'Proposal']) {
      expect(within(table).getByRole('columnheader', { name: head })).toBeInTheDocument();
    }
    const rows = within(table).getAllByRole('row').slice(1);
    expect(rows).toHaveLength(2);
    expect(within(rows[0] as HTMLElement).getByText('Field change')).toBeInTheDocument();
    expect(within(rows[0] as HTMLElement).getByText('Applied')).toBeInTheDocument();
    expect(within(rows[0] as HTMLElement).getByText('91%')).toBeInTheDocument();
    expect(within(rows[1] as HTMLElement).getByText('Waiting for review')).toBeInTheDocument();
    expect(within(rows[1] as HTMLElement).getByText('64%')).toBeInTheDocument();
    const proposal = within(rows[1] as HTMLElement).getByRole('link', { name: 'PC-14' });
    expect(proposal).toHaveAttribute('href', '/inbox/review?item=PC-14');
  });

  it('names the target company of an output next to its key', async () => {
    await open('/loops/L-1/runs/14');
    const table = await screen.findByRole('table', { name: 'Outputs' });
    expect(await within(table).findAllByText('Kestrel Robotics')).not.toHaveLength(0);
  });

  it('has no outputs section for a run with none', async () => {
    await open('/loops/L-1/runs/11');
    await heading('Run 11');
    expect(screen.queryByRole('table', { name: 'Outputs' })).toBeNull();
  });
});

describe('the run page: a test output (D12)', () => {
  const testRun = () => {
    const number = 70;
    addRun('L-2', number, {
      mode: 'test',
      status: 'test',
      outputs: [
        output({
          preview: {
            title: 'Digest: what changed this week',
            markdown:
              '## Highlights\n\n- **Four** tasks finished\n\n<script>window.__ran = 1</script>\n\n<img src="x" onerror="window.__ran = 2">\n\n[click](javascript:window.__ran=3)',
          },
        }),
      ],
    });
    return number;
  };

  it('shows the Test tag and the output as test only', async () => {
    const number = testRun();
    await open(`/loops/L-2/runs/${String(number)}`);
    const header = await screen.findByRole('group', { name: 'Run header' });
    expect(within(header).getByText('Test run')).toBeInTheDocument();
    const table = await screen.findByRole('table', { name: 'Outputs' });
    expect(within(table).getByText('Test only')).toBeInTheDocument();
  });

  it('opens the preview: the title and the Markdown body, with script and HTML inert', async () => {
    const number = testRun();
    await open(`/loops/L-2/runs/${String(number)}`);
    const user = userEvent.setup();
    const table = await screen.findByRole('table', { name: 'Outputs' });
    expect(screen.queryByText('Digest: what changed this week')).toBeNull();
    const toggle = within(table).getByRole('button', { name: 'Show preview' });
    expect(toggle).toHaveAttribute('aria-expanded', 'false');
    await user.click(toggle);
    expect(toggle).toHaveAttribute('aria-expanded', 'true');
    const preview = await screen.findByRole('region', { name: 'Preview' });
    expect(within(preview).getByText('Digest: what changed this week')).toBeInTheDocument();
    expect(within(preview).getByRole('heading', { name: 'Highlights' })).toBeInTheDocument();
    expect(within(preview).getByText('Four').tagName).toBe('STRONG');
    expect(preview.querySelector('script')).toBeNull();
    expect(preview.querySelector('img')).toBeNull();
    expect(preview.querySelector('[onerror]')).toBeNull();
    expect(preview.querySelector('a[href^="javascript:"]')).toBeNull();
    expect((window as unknown as { __ran?: number }).__ran).toBeUndefined();
  });

  it('shows nothing of a preview to someone who is not the owner', async () => {
    const number = testRun();
    await open(`/loops/L-2/runs/${String(number)}`, { user: 1 });
    await screen.findByRole('table', { name: 'Outputs' });
    expect(screen.queryByRole('button', { name: 'Show preview' })).toBeNull();
    expect(screen.queryByText('Digest: what changed this week')).toBeNull();
  });
});

describe('the run page: the log (D12)', () => {
  it('shows a row per event with the time and its words', async () => {
    addRun('L-2', 61, {
      events: [
        { seq: 1, at: '2026-10-20T09:00:00Z', kind: 'status', payload: { status: 'running' } },
        {
          seq: 2,
          at: '2026-10-20T09:00:02Z',
          kind: 'tool.call',
          payload: { tool: 'notes.create', args: { title: 'Digest' } },
        },
        {
          seq: 3,
          at: '2026-10-20T09:00:03Z',
          kind: 'tool.result',
          payload: { tool: 'notes.create', outcome: 'ok', value: { id: 'N-1' } },
        },
        {
          seq: 4,
          at: '2026-10-20T09:00:04Z',
          kind: 'message.agent',
          payload: { text: 'All done.' },
        },
        {
          seq: 5,
          at: '2026-10-20T09:00:05Z',
          kind: 'digest',
          payload: { tasks_read: 12, notes_read: 7, restricted: 0 },
        },
        { seq: 6, at: '2026-10-20T09:00:06Z', kind: 'host.started', payload: { thread: 'TH-2' } },
        {
          seq: 7,
          at: '2026-10-20T09:00:07Z',
          kind: 'sandbox.finished',
          payload: { succeeded: true },
        },
        {
          seq: 8,
          at: '2026-10-20T09:00:08Z',
          kind: 'egress.denied',
          payload: { host: 'blocked.example', port: 443, reason: 'not allowed' },
        },
        {
          seq: 9,
          at: '2026-10-20T09:00:09Z',
          kind: 'output',
          payload: { kind: 'entity_create', state: 'applied' },
        },
        { seq: 10, at: '2026-10-20T09:00:10Z', kind: 'something.new', payload: { a: 1 } },
        {
          seq: 11,
          at: '2026-10-20T09:00:11Z',
          kind: 'status',
          payload: { status: 'succeeded', error_class: null },
        },
      ],
    });
    await open('/loops/L-2/runs/61');
    const log = await screen.findByRole('table', { name: 'Run log' });
    const text = log.textContent;
    for (const expected of [
      'Started',
      'Called Create notes',
      '{"title":"Digest"}',
      'Create notes returned',
      'ok · 12 characters',
      'All done.',
      '12 tasks, 7 notes',
      'Machine started',
      'Machine finished',
      'blocked.example:443 (not allowed)',
      'Output: New item',
      'something.new',
      'Ended: Done',
    ]) {
      expect(text).toContain(expected);
    }
    expect(within(log).getAllByRole('row')).toHaveLength(12);
    expect(within(log).queryByRole('button', { name: 'Show more' })).toBeNull();
  });

  it('pages a long log by after_seq', async () => {
    const events = Array.from({ length: 130 }, (_, i) => ({
      seq: i + 1,
      at: '2026-10-20T09:00:00Z',
      kind: 'message.agent',
      payload: { text: `Step ${String(i + 1)}` },
    }));
    addRun('L-2', 62, { events });
    const gets = watchGets();
    await open('/loops/L-2/runs/62');
    const log = await screen.findByRole('table', { name: 'Run log' });
    expect(within(log).getAllByRole('row')).toHaveLength(101);
    const more = screen.getByRole('button', { name: 'Show more' });
    await userEvent.setup().click(more);
    await waitFor(() => {
      expect(within(log).getAllByRole('row')).toHaveLength(131);
    });
    expect(gets().some((p) => p.includes('/runs/62/events') && p.includes('after_seq=100'))).toBe(
      true,
    );
    expect(screen.queryByRole('button', { name: 'Show more' })).toBeNull();
  });
});

describe('the run page: a run whose content is the owners (D5, D12)', () => {
  it('shows the metadata and says the content is the owners, and never reads the log', async () => {
    const number = record('L-3').runs.at(-1)?.number ?? 1;
    const gets = watchGets();
    await open(`/loops/L-3/runs/${String(number)}`);
    await heading(`Run ${String(number)}`);
    const summary = await screen.findByRole('region', { name: 'Summary' });
    expect(within(summary).getByText('Content is visible to the owner only')).toBeInTheDocument();
    expect(screen.queryByRole('table', { name: 'Run log' })).toBeNull();
    const facts = await screen.findByRole('group', { name: 'Run facts' });
    expect(within(facts).getByText('Tool calls', { selector: 'dt' })).toBeInTheDocument();
    await new Promise((r) => setTimeout(r, 200));
    expect(gets().some((p) => p.includes('/events'))).toBe(false);
  });

  it('shows the log to the owner', async () => {
    const number = record('L-3').runs.at(-1)?.number ?? 1;
    await open(`/loops/L-3/runs/${String(number)}`, { user: 1 });
    expect(await screen.findByRole('table', { name: 'Run log' })).toBeInTheDocument();
    expect(screen.queryByText('Content is visible to the owner only')).toBeNull();
  });
});

describe('the run page: cancel (D12)', () => {
  const live = () =>
    addRun('L-2', 63, {
      status: 'running',
      finished_at: null,
      contentOwner: record('L-2').ownerId,
    });

  it('asks before it cancels a running run, then sends the cancel', async () => {
    live();
    await open('/loops/L-2/runs/63');
    const user = userEvent.setup();
    await user.click(await screen.findByRole('button', { name: 'Cancel run' }));
    const dialog = await screen.findByRole('dialog', { name: 'Cancel this run' });
    expect(writesTo(':cancel')).toHaveLength(0);
    await user.click(within(dialog).getByRole('button', { name: 'Cancel run' }));
    await waitFor(() => {
      expect(writesTo('/loops/L-2/runs/63:cancel')).toHaveLength(1);
    });
    expect(writesTo('/loops/L-2/runs/63:cancel')[0]?.idempotencyKey).toBeTruthy();
    const header = await screen.findByRole('group', { name: 'Run header' });
    expect(await within(header).findByText('Cancelled')).toBeInTheDocument();
    expect(screen.queryByRole('button', { name: 'Cancel run' })).toBeNull();
  });

  it('does not offer it for a finished run or to someone who cannot manage the loop', async () => {
    live();
    await open('/loops/L-2/runs/63', { user: 1 });
    await heading('Run 63');
    expect(screen.queryByRole('button', { name: 'Cancel run' })).toBeNull();
    const number = record('L-2').runs.find((r) => r.status === 'succeeded')?.number ?? 1;
    await open(`/loops/L-2/runs/${String(number)}`, { user: 0 });
    await heading(`Run ${String(number)}`);
    expect(screen.queryByRole('button', { name: 'Cancel run' })).toBeNull();
  });
});

describe('the run page: live (D4, D12)', () => {
  it('reads the run, the log after the last entry and the runs again on a change frame', async () => {
    startLoopsRealtime();
    const run = addRun('L-2', 64, {
      status: 'running',
      finished_at: null,
      contentOwner: record('L-2').ownerId,
      events: [
        { seq: 1, at: '2026-10-20T09:00:00Z', kind: 'status', payload: { status: 'running' } },
      ],
    });
    const gets = watchGets();
    await open('/loops/L-2/runs/64');
    const header = await screen.findByRole('group', { name: 'Run header' });
    expect(await within(header).findByText('Running')).toBeInTheDocument();
    const log = await screen.findByRole('table', { name: 'Run log' });
    await waitFor(() => {
      expect(subIdsFor('entity:L-2/run-64').length).toBeGreaterThan(0);
    });
    const runsBefore = gets().filter((p) => p.startsWith('/api/v1/loops/L-2/runs?')).length;

    run.status = 'succeeded';
    run.finished_at = '2026-10-20T09:00:30Z';
    run.events.push(
      {
        seq: 2,
        at: '2026-10-20T09:00:29Z',
        kind: 'message.agent',
        payload: { text: 'Finished up.' },
      },
      {
        seq: 3,
        at: '2026-10-20T09:00:30Z',
        kind: 'status',
        payload: { status: 'succeeded', error_class: null },
      },
    );
    act(() => {
      commitChange(['entity:L-2/run-64', 'collection:loop_runs'], {
        ref: 'L-2/run-64',
        event_type: 'loops.run.succeeded',
        op: 'updated',
        version: 1,
      });
    });
    expect(await within(header).findByText('Done')).toBeInTheDocument();
    expect(await within(log).findByText('Finished up.')).toBeInTheDocument();
    expect(gets().some((p) => p.includes('/runs/64/events') && p.includes('after_seq=1'))).toBe(
      true,
    );
    // Each entry once: the log did not start over.
    expect(within(log).getAllByRole('row')).toHaveLength(4);
    // Run activity: the loop's runs are read again, so the stats and the list follow.
    await waitFor(() => {
      expect(gets().filter((p) => p.startsWith('/api/v1/loops/L-2/runs?')).length).toBeGreaterThan(
        runsBefore,
      );
    });
  });
});
