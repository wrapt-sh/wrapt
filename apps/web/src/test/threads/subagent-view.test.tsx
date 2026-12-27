import { act, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { HttpResponse, http } from 'msw';
import { describe, expect, it } from 'vitest';
import type { ThreadEventV1 } from '@wrapt/api-client/platform';
import { mockThreads } from '@/mocks/threads';
import { open, server, setupThreadsWorld } from './harness';

/*
 * Subagents in the chat and the subagent view (TC7, mockup `subCard` and `subPane`): the card in
 * the parent chat, what stays out of it, the approval inside it, and the read-only view at
 * `?subagent=<id>`. The mock world filters `/events` by subagent like the server; these tests install
 * their own filter to record what the view asks.
 */
setupThreadsWorld();

const KEY = 'TH-2';
const SUB = 'toolu_01Subagent';
const REPORT = 'The comment is built in internal/gate/comment.go; the template is inline.';

const record = () => {
  const rec = mockThreads.threads.get(KEY);
  if (!rec) throw new Error('fixture');
  return rec;
};

function push(kind: string, data: unknown, extra: Partial<ThreadEventV1> = {}): ThreadEventV1 {
  const rec = record();
  const seq = (rec.events.at(-1)?.seq ?? 0) + 1;
  const event = {
    v: 1,
    thread: KEY,
    seq,
    at: `2026-12-04T10:00:${String(seq % 60).padStart(2, '0')}.000Z`,
    origin: 'chat',
    kind,
    data,
    ...extra,
  } as ThreadEventV1;
  rec.events.push(event);
  return event;
}

interface Seed {
  status?: 'running' | 'waiting' | 'done' | 'failed';
  listed?: boolean;
}

/** A subagent with a prompt, a tool call and a report; waiting adds an approval it asked. */
function seed({ status = 'done', listed = true }: Seed = {}) {
  const rec = record();
  push('tool.started', {
    call_id: SUB,
    family: 'subagent',
    name: 'Agent',
    input: {
      description: 'Map the gate renderer',
      prompt: 'Find where the PR comment is built.',
      subagent_type: 'Explore',
    },
  });
  push(
    'tool.started',
    {
      call_id: 'inner-1',
      family: 'shell',
      name: 'Bash',
      input: { command: 'grep -rn renderGate internal' },
    },
    { parent: SUB },
  );
  push(
    'tool.completed',
    {
      call_id: 'inner-1',
      status: 'ok',
      summary: '3 matches',
      output: 'internal/gate/comment.go:12',
    },
    { parent: SUB },
  );
  if (status === 'waiting') {
    push(
      'approval.requested',
      {
        approval_id: 'ap-sub-1',
        kind: 'tool',
        details: { tool: 'Bash', command: 'go test ./internal/gate/...' },
      },
      { parent: SUB },
    );
    rec.approvals.push({
      id: 'ap-sub-1',
      kind: 'tool',
      tool: 'Bash',
      request: { tool: 'Bash', command: 'go test ./internal/gate/...' },
      status: 'pending',
      decision: null,
      decided_by: null,
      decided_at: null,
      message: null,
      requested_at: '2026-12-04T10:00:30.000Z',
      subagent: SUB,
    });
  }
  if (status === 'done' || status === 'failed')
    push('tool.completed', {
      call_id: SUB,
      status: status === 'done' ? 'ok' : 'error',
      output: REPORT,
    });
  if (listed)
    rec.thread.subagents = [
      {
        id: SUB,
        kind: 'Explore',
        title: 'Map the gate renderer',
        status,
        started_at: '2026-12-04T10:00:00.000Z',
        ...(status === 'done' || status === 'failed'
          ? { finished_at: '2026-12-04T10:00:41.000Z' }
          : {}),
      },
    ];
}

/** `GET /events?subagent=`: the subagent's events and the two of its own call; records the asks. */
function serveSubagentEvents(asked: string[] = []) {
  server.use(
    http.get('/api/v1/threads/:key/events', ({ request }) => {
      const url = new URL(request.url);
      const sub = url.searchParams.get('subagent');
      const all = record().events;
      const events =
        sub === null
          ? all
          : all.filter(
              (e) =>
                e.parent === sub ||
                (e.kind.startsWith('tool.') && (e.data as { call_id?: string }).call_id === sub),
            );
      if (sub !== null) asked.push(sub);
      const after = Number(
        url.searchParams.get('after') ?? Number(url.searchParams.get('from') ?? 1) - 1,
      );
      const page = events.filter((e) => e.seq > after);
      return HttpResponse.json({ events: page, head: all.at(-1)?.seq ?? 0 });
    }),
  );
}

const conversation = async () => screen.findByRole('region', { name: 'Conversation' });

describe('the card in the parent chat', () => {
  it('shows the kind, the title and the state, and keeps the subagent\u2019s own work out', async () => {
    seed();
    serveSubagentEvents();
    await open(`/threads/${KEY}`);
    const region = await conversation();
    const card = await within(region).findByRole('button', { name: /Map the gate renderer/ });
    expect(within(card).getByText('Explore')).toBeVisible();
    expect(within(card).getByText('Done in 41 s')).toBeVisible();
    expect(within(card).getByRole('img', { name: 'Done' })).toBeVisible();
    expect(within(region).queryByText(/grep -rn renderGate/)).toBeNull();
    expect(within(region).queryByText(SUB)).toBeNull();
  });

  it('shows Working while it runs', async () => {
    seed({ status: 'running' });
    serveSubagentEvents();
    await open(`/threads/${KEY}`);
    // The list nests the subagent too (a row with the same name): the card is in the chat.
    const card = await within(await conversation()).findByRole('button', {
      name: /Map the gate renderer/,
    });
    expect(within(card).getByText('Working…')).toBeVisible();
    expect(within(card).getByRole('img', { name: 'Working' })).toBeVisible();
  });

  it('shows its approval inside the card, and resolves it', async () => {
    const user = userEvent.setup();
    seed({ status: 'waiting' });
    serveSubagentEvents();
    await open(`/threads/${KEY}`);
    const region = await conversation();
    const header = await within(region).findByRole('button', { name: /Map the gate renderer/ });
    expect(within(header).getByText('Waiting for your approval')).toBeVisible();
    const approval = await within(region).findByRole('group', { name: 'Allow Bash?' });
    expect(within(approval).getByText('go test ./internal/gate/...')).toBeVisible();
    expect(header.closest('[data-slot="subagent-card"]')).toContainElement(approval);
    await user.click(within(approval).getByRole('button', { name: 'Allow once' }));
    await waitFor(() => {
      expect(record().approvals.find((a) => a.id === 'ap-sub-1')?.status).toBe('resolved');
    });
    expect(record().approvals.find((a) => a.id === 'ap-sub-1')?.decision).toBe('allow_once');
  });

  it('opens the view with ?subagent= and keeps the mode', async () => {
    const user = userEvent.setup();
    seed();
    serveSubagentEvents();
    const { router } = await open(`/threads/${KEY}?mode=chat`);
    await user.click(await screen.findByRole('button', { name: /Map the gate renderer/ }));
    await waitFor(() => {
      expect(router.state.location.search).toMatchObject({ subagent: SUB, mode: 'chat' });
    });
    expect(router.state.location.pathname).toBe(`/threads/${KEY}`);
  });
});

describe('the subagent view', () => {
  it('asks for the subagent\u2019s events and shows the prompt, the tool cards, the report and the endnote', async () => {
    const asked: string[] = [];
    seed();
    serveSubagentEvents(asked);
    await open(`/threads/${KEY}?subagent=${SUB}`);
    const heading = await screen.findByRole('heading', { name: 'Map the gate renderer' });
    expect(heading).toBeVisible();
    expect(asked).toContain(SUB);
    expect(await screen.findByText(/Explore subagent · started by .+ at \d\d:\d\d/)).toBeVisible();
    expect(screen.getByText('Find where the PR comment is built.')).toBeVisible();
    expect(await screen.findByText('grep -rn renderGate internal')).toBeVisible();
    expect(screen.getByText(/Report to .+ · 41 s/)).toBeVisible();
    expect(screen.getByText(REPORT)).toBeVisible();
    const header = heading.closest('header') as HTMLElement;
    expect(within(header).getByText('Done')).toBeVisible();
    expect(within(header).getByRole('button', { name: 'Back to the thread' })).toBeVisible();
    expect(
      screen.getByText(
        /Subagents work for .+ and can\u2019t be messaged\. To steer this one, message the thread\./,
      ),
    ).toBeVisible();
    expect(screen.queryByRole('textbox')).toBeNull();
    expect(document.body.textContent).not.toContain(SUB);
  });

  it('shows the approval of a waiting subagent and resolves it', async () => {
    const user = userEvent.setup();
    seed({ status: 'waiting' });
    serveSubagentEvents();
    await open(`/threads/${KEY}?subagent=${SUB}`);
    const approval = await screen.findByRole('group', { name: 'Allow Bash?' });
    const header = (await screen.findByRole('heading', { name: 'Map the gate renderer' })).closest(
      'header',
    ) as HTMLElement;
    expect(within(header).getByText('Waiting for you')).toBeVisible();
    await user.click(within(approval).getByRole('button', { name: 'Allow once' }));
    await waitFor(() => {
      expect(record().approvals.find((a) => a.id === 'ap-sub-1')?.status).toBe('resolved');
    });
  });

  it('works from the boundary events when the thread does not list the subagent', async () => {
    seed({ listed: false });
    serveSubagentEvents();
    await open(`/threads/${KEY}?subagent=${SUB}`);
    expect(await screen.findByRole('heading', { name: 'Map the gate renderer' })).toBeVisible();
    expect(await screen.findByText(REPORT)).toBeVisible();
  });

  it('goes back to the thread with the back button, the crumb and the endnote button', async () => {
    const user = userEvent.setup();
    seed();
    serveSubagentEvents();
    const { router } = await open(`/threads/${KEY}?subagent=${SUB}`);
    await screen.findByRole('heading', { name: 'Map the gate renderer' });
    await user.click(screen.getByRole('button', { name: 'Back to the thread' }));
    await waitFor(() => {
      expect(router.state.location.search).not.toHaveProperty('subagent');
    });
    expect(
      await within(await conversation()).findByRole('button', { name: /Map the gate renderer/ }),
    ).toBeVisible();
    await act(async () => {
      await router.navigate({
        to: '/threads/$key',
        params: { key: KEY },
        search: { subagent: SUB },
      });
    });
    await user.click(await screen.findByRole('button', { name: 'Back to thread' }));
    await waitFor(() => {
      expect(router.state.location.search).not.toHaveProperty('subagent');
    });
  });

  it('says so for an id that is not a subagent of the thread', async () => {
    seed();
    serveSubagentEvents();
    await open(`/threads/${KEY}?subagent=nope`);
    expect(await screen.findByText('This subagent was not found.')).toBeVisible();
    expect(screen.getByRole('link', { name: 'Back to the thread' })).toBeVisible();
    expect(screen.queryByRole('textbox')).toBeNull();
  });
});
