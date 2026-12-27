import { entityKey } from '@wrapt/api-client/query';
import { screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { http, HttpResponse } from 'msw';
import { describe, expect, it } from 'vitest';
import { modules } from '@/modules';
import { mockLoops } from '@/mocks/loops';
import { addMockDraft, open, queryClient, server, setupLoopsWorld, writesTo } from './harness';

setupLoopsWorld();

const heading = (name: string | RegExp) => screen.findByRole('heading', { level: 2, name });
const tile = async (name: string) =>
  within(await screen.findByRole('group', { name })).getByTestId('stat-value');
const pane = () => screen.findByRole('region', { name: 'Loop' });
const record = (key: string) => {
  const found = mockLoops.loops.get(key);
  if (!found) throw new Error(`no fixture ${key}`);
  return found;
};

describe('the loop header (C2, D7)', () => {
  it('shows the key, status, owner, trigger and the next fire of an active loop', async () => {
    await open('/loops/L-2');
    await heading('Enrich paying customers');
    const header = await screen.findByRole('group', { name: 'Loop header' });
    expect(within(header).getByText('L-2')).toBeInTheDocument();
    expect(within(header).getByText('Active')).toBeInTheDocument();
    expect(await within(header).findByText('Maya Lind')).toBeInTheDocument();
    expect(within(header).getByText(/^Every night at 02:23/)).toBeInTheDocument();
    expect(within(header).getByText(/^Next: /)).toBeInTheDocument();
  });

  it("marks the agent with its own logo at the mockup's 24 px (.d-meta .agent-mark), named by its label", async () => {
    await open('/loops/L-2');
    const header = await screen.findByRole('group', { name: 'Loop header' });
    const mark = within(header).getByRole('img', { name: 'Claude Code' });
    expect(mark).toHaveAttribute('data-agent', 'claude');
    expect(mark).toHaveAttribute('width', '24');
  });

  it('names the owner and the linked task, never ids', async () => {
    await open('/loops/L-3');
    const header = await screen.findByRole('group', { name: 'Loop header' });
    expect(await within(header).findByText('Tom Becker')).toBeInTheDocument();
    expect(within(header).getByRole('link', { name: /T-193/ })).toBeInTheDocument();
    expect(header.textContent).not.toMatch(/0192f3a0/);
  });

  it('shows Run now, Test and Pause for the owner of an active loop', async () => {
    await open('/loops/L-2');
    await heading('Enrich paying customers');
    expect(screen.getByRole('button', { name: 'Run now' })).toBeEnabled();
    expect(screen.getByRole('button', { name: 'Test' })).toBeEnabled();
    expect(screen.getByRole('button', { name: 'Pause' })).toBeEnabled();
    expect(screen.queryByRole('button', { name: 'Resume' })).toBeNull();
    expect(screen.queryByRole('button', { name: /^Publish/ })).toBeNull();
  });

  it('offers a member who is not the owner only Test and the read-only menu entries', async () => {
    await open('/loops/L-2', { user: 1 });
    await heading('Enrich paying customers');
    expect(screen.getByRole('button', { name: 'Test' })).toBeEnabled();
    expect(screen.queryByRole('button', { name: 'Run now' })).toBeNull();
    expect(screen.queryByRole('button', { name: 'Pause' })).toBeNull();
    await userEvent.setup().click(screen.getByRole('button', { name: 'More actions' }));
    expect(await screen.findByRole('menuitem', { name: 'Versions' })).toBeInTheDocument();
    expect(screen.getByRole('menuitem', { name: 'Duplicate' })).toBeInTheDocument();
    expect(screen.queryByRole('menuitem', { name: 'Edit' })).toBeNull();
    expect(screen.queryByRole('menuitem', { name: 'Archive' })).toBeNull();
  });

  it('shows the owner Edit, Versions, Duplicate and Archive in the menu', async () => {
    await open('/loops/L-2');
    await heading('Enrich paying customers');
    await userEvent.setup().click(screen.getByRole('button', { name: 'More actions' }));
    for (const name of ['Edit', 'Versions', 'Duplicate', 'Archive']) {
      expect(await screen.findByRole('menuitem', { name })).toBeInTheDocument();
    }
  });

  it('shows a paused loop with Resume, Run now and the pause banner naming who paused it', async () => {
    await open('/loops/L-8');
    await heading('Revenue movement alerts');
    expect(await screen.findByText('Next: Paused')).toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Resume' })).toBeEnabled();
    expect(screen.getByRole('button', { name: 'Run now' })).toBeEnabled();
    expect(screen.queryByRole('button', { name: 'Pause' })).toBeNull();
    const banner = await screen.findByRole('note', { name: 'Pause' });
    expect(await within(banner).findByText(/^Paused .* by Maya Lind: /)).toBeInTheDocument();
  });

  it.each([
    ['auto_failures', 'Paused after 3 failed runs in a row'],
    ['permission_revoked', 'Stopped: The owner lost access to a module'],
    ['frozen', 'Frozen by an admin: Audit week'],
  ] as const)('words the %s pause banner', async (cause, text) => {
    const loop = record('L-8');
    loop.paused = {
      cause,
      reason:
        cause === 'auto_failures'
          ? null
          : cause === 'frozen'
            ? 'Audit week'
            : 'The owner lost access to a module',
      paused_at: '2026-10-20T10:00:00Z',
      cancel_running: false,
    };
    await open('/loops/L-8');
    expect(await screen.findByText(text)).toBeInTheDocument();
  });

  it('shows a draft with Test highlighted and Publish v1, and says why an unavailable loop cannot run', async () => {
    await open('/loops/L-6');
    await heading(/Triage production errors/);
    const banner = await screen.findByRole('note', { name: 'Unavailable' });
    const test = screen.getByRole('button', { name: 'Test' });
    expect(test).toBeDisabled();
    expect(test).toHaveAttribute('title', expect.stringMatching(/^Not available yet/));
    const publish = screen.getByRole('button', { name: 'Publish v1' });
    expect(publish).toBeDisabled();
    expect(publish).toHaveAttribute('title', expect.stringMatching(/^Not available yet/));
    expect(screen.queryByRole('button', { name: 'Run now' })).toBeNull();
    expect(banner).toHaveTextContent(/Not available yet/);
    expect(
      within(await screen.findByRole('group', { name: 'Loop header' })).getByText('Draft'),
    ).toBeInTheDocument();
    expect(screen.getByText('Starts when published')).toBeInTheDocument();
  });
});

describe('starting runs (C2)', () => {
  it('Run now sends a normal run of the current version and is disabled while it is active', async () => {
    await open('/loops/L-2');
    const user = userEvent.setup();
    await user.click(await screen.findByRole('button', { name: 'Run now' }));
    await waitFor(() => {
      expect(writesTo('/loops/L-2:run')).toHaveLength(1);
    });
    expect(writesTo('/loops/L-2:run')[0]?.body).toEqual({ mode: 'normal', version: 'current' });
    expect(writesTo('/loops/L-2:run')[0]?.idempotencyKey).toBeTruthy();
    const again = await screen.findByRole('button', { name: 'Run now' });
    await waitFor(() => {
      expect(again).toBeDisabled();
    });
    expect(again).toHaveAttribute('title', 'A run of this loop is already in progress');
    const history = await screen.findByRole('table', { name: 'Run history' });
    expect(await within(history).findByText('Queued')).toBeInTheDocument();
  });

  it('Test runs the current version when there is no draft', async () => {
    await open('/loops/L-2');
    await userEvent.setup().click(await screen.findByRole('button', { name: 'Test' }));
    await waitFor(() => {
      expect(writesTo('/loops/L-2:run')).toHaveLength(1);
    });
    expect(writesTo('/loops/L-2:run')[0]?.body).toEqual({ mode: 'test', version: 'current' });
  });

  it('Test runs the draft when one exists', async () => {
    addMockDraft('L-2', 'A draft of the instructions.');
    await open('/loops/L-2');
    await userEvent.setup().click(await screen.findByRole('button', { name: 'Test' }));
    await waitFor(() => {
      expect(writesTo('/loops/L-2:run')).toHaveLength(1);
    });
    expect(writesTo('/loops/L-2:run')[0]?.body).toEqual({ mode: 'test', version: 'draft' });
  });

  it('a member can start a test run of a loop they do not own', async () => {
    await open('/loops/L-2', { user: 1 });
    await userEvent.setup().click(await screen.findByRole('button', { name: 'Test' }));
    await waitFor(() => {
      expect(writesTo('/loops/L-2:run')).toHaveLength(1);
    });
    expect(screen.queryByText(/Only the loop/)).toBeNull();
  });

  it('answers a refused run with the sentence for its reason', async () => {
    mockLoops.agentAvailable = false;
    await open('/loops/L-2');
    await userEvent.setup().click(await screen.findByRole('button', { name: 'Run now' }));
    const banner = await screen.findByRole('note', { name: 'Unavailable' });
    expect(banner).toHaveTextContent(/cannot run in this workspace yet/);
    expect(screen.getByRole('button', { name: 'Run now' })).toBeDisabled();
  });
});

describe('pausing and resuming (C2)', () => {
  it('asks for a reason, sends cancel_running and shows the banner', async () => {
    await open('/loops/L-2');
    const user = userEvent.setup();
    await user.click(await screen.findByRole('button', { name: 'Pause' }));
    const dialog = await screen.findByRole('dialog', { name: 'Pause this loop' });
    const confirm = within(dialog).getByRole('button', { name: 'Pause loop' });
    expect(confirm).toBeDisabled();
    await user.type(within(dialog).getByRole('textbox', { name: 'Reason' }), 'Vendor outage');
    await user.click(within(dialog).getByRole('checkbox', { name: /cancel the run in progress/i }));
    await user.click(confirm);
    await waitFor(() => {
      expect(writesTo('/loops/L-2:pause')).toHaveLength(1);
    });
    expect(writesTo('/loops/L-2:pause')[0]?.body).toEqual({
      reason: 'Vendor outage',
      cancel_running: true,
    });
    expect(writesTo('/loops/L-2:pause')[0]?.ifMatch).toMatch(/^"\d+"$/);
    expect(await screen.findByRole('button', { name: 'Resume' })).toBeInTheDocument();
    expect(await screen.findByText(/by Maya Lind: Vendor outage/)).toBeInTheDocument();
    expect(screen.getByText('Next: Paused')).toBeInTheDocument();
  });

  it('Resume sends the version and brings the loop back', async () => {
    await open('/loops/L-8');
    await userEvent.setup().click(await screen.findByRole('button', { name: 'Resume' }));
    await waitFor(() => {
      expect(writesTo('/loops/L-8:resume')).toHaveLength(1);
    });
    expect(await screen.findByRole('button', { name: 'Pause' })).toBeInTheDocument();
    expect(screen.queryByRole('note', { name: 'Pause' })).toBeNull();
  });

  it('a frozen loop is resumed by admins only', async () => {
    record('L-8').paused = {
      cause: 'frozen',
      reason: 'Audit week',
      paused_at: '2026-10-20T10:00:00Z',
      cancel_running: false,
    };
    record('L-8').ownerId = record('L-3').ownerId;
    await open('/loops/L-8', { user: 1 });
    await heading('Revenue movement alerts');
    expect(screen.getByRole('button', { name: 'Resume' })).toBeDisabled();
    expect(screen.getByRole('button', { name: 'Resume' })).toHaveAttribute(
      'title',
      'Only an admin can resume a frozen loop',
    );
  });

  it('a 412 on pause refetches and says what changed, without pausing again', async () => {
    await open('/loops/L-2');
    const user = userEvent.setup();
    await user.click(await screen.findByRole('button', { name: 'Pause' }));
    const dialog = await screen.findByRole('dialog', { name: 'Pause this loop' });
    await user.type(within(dialog).getByRole('textbox', { name: 'Reason' }), 'Stop');
    record('L-2').version += 1;
    await user.click(within(dialog).getByRole('button', { name: 'Pause loop' }));
    expect(await screen.findByText(/This loop changed/)).toBeInTheDocument();
    await waitFor(() => {
      expect(writesTo('/loops/L-2:pause')).toHaveLength(1);
    });
    expect(record('L-2').status).toBe('active');
  });
});

describe('the stats tiles (C2)', () => {
  it('shows runs, succeeded, the typical run and tokens of the last 7 days', async () => {
    await open('/loops/L-2');
    expect(await tile('Runs, last 7 days')).toHaveTextContent('7');
    expect(await tile('Succeeded')).toHaveTextContent('100%');
    expect(await tile('Typical run')).toHaveTextContent(/^\d+m \d{2}s$/);
    expect(await tile('Tokens, last 7 days')).toHaveTextContent(/^\d+(\.\d)?k$/);
    expect(screen.queryByText(/Cost/)).toBeNull();
  });

  it('shows dashes for a loop that never ran', async () => {
    await open('/loops/L-6');
    expect(await tile('Runs, last 7 days')).toHaveTextContent('0');
    expect(await tile('Succeeded')).toHaveTextContent('–');
    expect(await tile('Typical run')).toHaveTextContent('–');
    expect(await tile('Tokens, last 7 days')).toHaveTextContent('0');
  });
});

describe('the facts of a loop (C2)', () => {
  it('lists what it writes, how its results are handled and where it runs; no Reads row (D13)', async () => {
    await open('/loops/L-2');
    const facts = await screen.findByRole('group', { name: 'About this loop' });
    expect(within(facts).queryByText('Reads')).toBeNull();
    expect(within(facts).queryByText('Web search')).toBeNull();
    expect(within(facts).getByText('Update customer in Revenue analytics')).toBeInTheDocument();
    expect(within(facts).getByText('Apply automatically')).toBeInTheDocument();
    expect(within(facts).getByText('Agent without a machine')).toBeInTheDocument();
  });

  it('words the policy and the class of the loop with a threshold', async () => {
    await open('/loops/L-1');
    const facts = await screen.findByRole('group', { name: 'About this loop' });
    expect(
      within(facts).getByText('Apply at 80% confidence or higher, review the rest'),
    ).toBeInTheDocument();
  });

  it('says a VM loop runs on a fresh VM', async () => {
    await open('/loops/L-6');
    const facts = await screen.findByRole('group', { name: 'About this loop' });
    expect(within(facts).getByText(/A fresh wrapt VM per run/)).toBeInTheDocument();
  });
});

describe('the run history (C2)', () => {
  it('lists the runs with When, Result, Summary and Took, each opening its run', async () => {
    const { router } = await open('/loops/L-2');
    const table = await screen.findByRole('table', { name: 'Run history' });
    const rows = await within(table).findAllByRole('row');
    expect(rows.length).toBeGreaterThan(3);
    const first = rows[1];
    if (!first) throw new Error('no row');
    expect(within(first).getByText('Done')).toBeInTheDocument();
    expect(
      within(first).getByText('6 new Stripe customers enriched, 11 refreshed'),
    ).toBeInTheDocument();
    expect(within(first).getByText('5m 48s')).toBeInTheDocument();
    await userEvent.setup().click(within(first).getByRole('link'));
    await waitFor(() => {
      expect(router.state.location.pathname).toMatch(/^\/loops\/L-2\/runs\/\d+$/);
    });
  });

  it('shows refs of a summary as chips', async () => {
    await open('/loops/L-1');
    const table = await screen.findByRole('table', { name: 'Run history' });
    const chip = await within(table).findAllByRole('link', { name: 'Kestrel Robotics' });
    expect(within(table).queryByText('C-kestrel')).toBeNull();
    expect(chip.length).toBeGreaterThan(0);
    expect(table).toHaveTextContent('4 fields written, 1 waiting for review');
  });

  it('shows a failed run with its status and no summary', async () => {
    await open('/loops/L-1');
    const table = await screen.findByRole('table', { name: 'Run history' });
    expect(await within(table).findByText('Failed')).toBeInTheDocument();
    expect(within(table).getByText('The run stopped on an error')).toBeInTheDocument();
  });

  it('shows "Visible to the owner" in place of the summary of a run the viewer cannot read', async () => {
    await open('/loops/L-3');
    const table = await screen.findByRole('table', { name: 'Run history' });
    const rows = await within(table).findAllByText('Visible to the owner');
    expect(rows.length).toBeGreaterThan(0);
    expect(within(table).queryByText(/Digest posted/)).toBeNull();
    expect(within(table).getAllByText('Done').length).toBeGreaterThan(0);
  });

  it('says when the loop will run next, or that it runs only when started, with no runs yet', async () => {
    record('L-2').runs = [];
    await open('/loops/L-2');
    expect(await screen.findByText(/^Next run /)).toBeInTheDocument();
    expect(within(await pane()).queryByRole('table', { name: 'Run history' })).toBeNull();
  });

  it('says a draft has no runs yet', async () => {
    await open('/loops/L-6');
    expect(await screen.findByText(/No runs yet/)).toBeInTheDocument();
  });

  it('shows more runs with "Show more"', async () => {
    const runs = Array.from({ length: 3 }, (_, i) => ({
      id: `0198f0c0-9000-7000-8000-00000000000${String(i)}`,
      loop_key: 'L-2',
      ref: `L-2/run-${String(100 + i)}`,
      number: 100 + i,
      version: 1,
      mode: 'normal',
      status: 'succeeded',
      summary: `Page run ${String(i)}`,
      content_restricted: false,
      queued_at: '2026-10-19T09:00:00Z',
      started_at: '2026-10-19T09:00:00Z',
      finished_at: '2026-10-19T09:01:00Z',
      trigger_kind: 'cron',
      trigger_key: 'cron:0',
      attempt: 1,
      tool_calls: 0,
      proposals: 0,
      task_creates: 0,
      writes: 0,
      turns: 0,
      usage: {},
    }));
    server.use(
      http.get('/api/v1/loops/L-2/runs', ({ request }) => {
        const cursor = new URL(request.url).searchParams.get('cursor');
        return HttpResponse.json(
          cursor === 'next'
            ? { items: runs.slice(2), next_cursor: null }
            : { items: runs.slice(0, 2), next_cursor: 'next' },
        );
      }),
    );
    await open('/loops/L-2');
    const table = await screen.findByRole('table', { name: 'Run history' });
    expect(await within(table).findByText('Page run 0')).toBeInTheDocument();
    expect(within(table).queryByText('Page run 2')).toBeNull();
    await userEvent.setup().click(screen.getByRole('button', { name: 'Show more' }));
    expect(await within(table).findByText('Page run 2')).toBeInTheDocument();
    expect(screen.queryByRole('button', { name: 'Show more' })).toBeNull();
  });
});

const entityOptions = (ref: string) => {
  const spec = modules.find((m) => m.id === 'loops')?.refs[0];
  if (!spec) throw new Error('the loops module has no ref spec');
  return spec.entityQuery(ref);
};

describe('cache shapes (D4)', () => {
  const anything: unknown = expect.anything();
  const entity = () => queryClient.getQueryData<Record<string, unknown>>(entityKey('loops', 'L-1'));
  const listKey = () => ['loops', 'list', 'loops', {}] as const;

  it('keeps detail on the entity and the list extras on the list, list first', async () => {
    const { router } = await open('/loops');
    await waitFor(() => {
      expect(router.state.location.pathname).toBe('/loops/L-1');
    });
    await heading('Enrich new CRM companies');
    await waitFor(() => {
      expect(entity()).toMatchObject({ ref: 'L-1', detail: { stats: anything } });
    });
    expect(entity()).not.toHaveProperty('pending_reviews');
    expect(entity()).not.toHaveProperty('trigger_summary');
    const cached = queryClient.getQueryData<{ page: { items: Record<string, unknown>[] } }>(
      listKey(),
    );
    expect(cached?.page.items[0]).toHaveProperty('pending_reviews');
    expect(cached).not.toHaveProperty('ref');
  });

  it('keeps both shapes when the detail is fetched before the list', async () => {
    await queryClient.query(entityOptions('L-1') as never);
    await open('/loops/L-1');
    await screen.findByRole('navigation', { name: 'Loops' });
    await waitFor(() => {
      expect(queryClient.getQueryData(listKey())).toBeDefined();
    });
    expect(entity()).toMatchObject({ detail: { loop: { ref: 'L-1' } } });
    expect(entity()).not.toHaveProperty('runs_7d');
  });

  it('keeps both shapes after each is refetched', async () => {
    await open('/loops/L-1');
    await heading('Enrich new CRM companies');
    await queryClient.refetchQueries({ queryKey: listKey() });
    await queryClient.refetchQueries({ queryKey: entityKey('loops', 'L-1') });
    expect(entity()).toMatchObject({ ref: 'L-1', detail: { stats: anything } });
    expect(entity()).not.toHaveProperty('pending_reviews');
    const cached = queryClient.getQueryData<{ page: { items: Record<string, unknown>[] } }>(
      listKey(),
    );
    expect(cached?.page.items.find((i) => i['key'] === 'L-1')).toHaveProperty('runs_7d');
  });
});
