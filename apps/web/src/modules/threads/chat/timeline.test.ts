import { describe, expect, it } from 'vitest';
import type { ApprovalView, SubagentView, ThreadEventV1 } from '../types';
import { EMPTY_DELTAS, reduceDeltas } from './deltas';
import { mergeEvents } from './events';
import { clockTime } from '../format';
import {
  buildTimeline,
  inputSummary,
  subagentCall,
  systemCard,
  toolCall,
  type SubagentRow,
} from './timeline';

let seq = 0;
const ev = (kind: string, data: unknown, extra: Partial<ThreadEventV1> = {}): ThreadEventV1 =>
  ({
    v: 1,
    thread: 'TH-1',
    seq: ++seq,
    at: `2026-10-25T10:00:${String(seq).padStart(2, '0')}.000Z`,
    origin: 'chat',
    kind,
    data,
    ...extra,
  }) as ThreadEventV1;
const reset = () => {
  seq = 0;
};
const rowsOf = (events: ThreadEventV1[], approvals: ApprovalView[] = []) =>
  buildTimeline(events, EMPTY_DELTAS, approvals).rows;

describe('buildTimeline', () => {
  it('carries text_ref of a message stored as a blob', () => {
    reset();
    const rows = rowsOf([ev('message.user', { text_ref: 'blob:b1', by: 'u1' })]);
    expect(rows[0]).toMatchObject({ kind: 'user', text: '', textRef: 'blob:b1' });
    const plain = rowsOf([ev('message.user', { text: 'Hi', by: 'u1' })]);
    expect(plain[0]).not.toHaveProperty('textRef');
  });

  it('says at the message that it may not have arrived, and that it was sent again', () => {
    reset();
    const lost = ev('message.user', { text: 'Push it', by: 'u1' });
    const note = ev('system', {
      code: 'message.undelivered',
      text: 'This message may not have reached the agent.',
      message: lost.seq,
    });
    const rows = rowsOf([lost, note]);
    expect(rows).toHaveLength(1);
    expect(rows[0]).toMatchObject({ kind: 'user', undelivered: 'open', queued: false });

    const again = ev('message.user', { text: 'Push it', by: 'u1', resend_of: lost.seq });
    const after = rowsOf([lost, note, again]);
    expect(after).toHaveLength(2);
    expect(after[0]).toMatchObject({ kind: 'user', undelivered: 'resent' });
    expect(after[1]).not.toHaveProperty('undelivered');
  });

  it('a message posted during a turn that may not have arrived is not queued any more', () => {
    reset();
    const turn = ev('turn.started', {});
    const lost = ev('message.user', { text: 'And then', by: 'u1' });
    const note = ev('system', { code: 'message.undelivered', text: 'x', message: lost.seq });
    expect(rowsOf([turn, lost])[0]).toMatchObject({ queued: true });
    expect(rowsOf([turn, lost, note])[0]).toMatchObject({ queued: false, undelivered: 'open' });
  });

  it('keeps the note when its message is not loaded', () => {
    reset();
    const rows = rowsOf([
      ev('system', { code: 'message.undelivered', text: 'A message got lost.', message: 900 }),
    ]);
    expect(rows[0]).toMatchObject({ kind: 'system', card: 'note', text: 'A message got lost.' });
  });

  it('maps every v1 kind to its row', () => {
    reset();
    const events = [
      ev('turn.started', {}),
      ev('message.user', { text: 'Hello', by: 'u1' }),
      ev('reasoning', { summary: 'Thinking about the gate' }),
      ev('tool.started', {
        call_id: 'c1',
        family: 'shell',
        name: 'Bash',
        input: { command: 'ls -la\nmore' },
      }),
      ev('tool.completed', {
        call_id: 'c1',
        status: 'ok',
        summary: 'ok',
        exit_code: 0,
        output: 'a',
      }),
      ev('file.changed', {
        path: 'a.go',
        change: 'modified',
        additions: 3,
        deletions: 1,
        diff: 'd',
      }),
      ev('message.agent', { msg_id: 'm1', text: 'Done' }),
      ev('usage', { model: 'x', input: 1, cache_read: 0, cache_write: 0, output: 1 }),
      ev('system', { code: 'finished', text: 'Finished' }, { origin: 'system' }),
      ev('turn.completed', { status: 'interrupted' }),
      ev('turn.completed', { status: 'failed', error: 'boom' }),
      ev('turn.completed', { status: 'done' }),
    ];
    const rows = rowsOf(events);
    expect(rows.map((r) => r.kind)).toEqual([
      'user',
      'reasoning',
      'tool',
      'file',
      'agent',
      'system',
      'turn',
      'turn',
    ]);
    const tool = rows.find((r) => r.kind === 'tool');
    expect(tool).toMatchObject({ call: 'ls -la', status: 'ok', exitCode: 0, output: 'a' });
    expect(rows.filter((r) => r.kind === 'turn')).toMatchObject([
      { status: 'interrupted' },
      { status: 'failed', error: 'boom' },
    ]);
  });

  it('pairs a tool by call_id even when other rows come between', () => {
    reset();
    const rows = rowsOf([
      ev('tool.started', { call_id: 'a', family: 'read', name: 'Read', input: {} }),
      ev('tool.started', { call_id: 'b', family: 'read', name: 'Read', input: {} }),
      ev('tool.completed', { call_id: 'b', status: 'error', summary: 'no' }),
      ev('tool.completed', { call_id: 'a', status: 'ok', output_ref: 'blob:1' }),
    ]);
    expect(rows).toMatchObject([
      { callId: 'a', status: 'ok', outputRef: 'blob:1' },
      { callId: 'b', status: 'error', summary: 'no' },
    ]);
  });

  it('makes a card for a completion without a start', () => {
    reset();
    const rows = rowsOf([
      ev('tool.completed', { call_id: 'x', status: 'ok', name: 'rg', family: 'search' }),
    ]);
    expect(rows).toMatchObject([
      { kind: 'tool', callId: 'x', name: 'rg', family: 'search', status: 'ok' },
    ]);
  });

  it('ignores an unknown kind and keeps the rest', () => {
    reset();
    const rows = rowsOf([
      ev('hologram', { a: 1 }),
      ev('message.agent', { msg_id: 'm', text: 'ok' }),
    ]);
    expect(rows.map((r) => r.kind)).toEqual(['agent']);
  });

  it('pins the latest plan.updated and draws no row for it', () => {
    reset();
    const out = buildTimeline(
      [
        ev('plan.updated', { items: [{ text: 'one', status: 'pending' }] }),
        ev('plan.updated', { items: [{ text: 'one', status: 'completed' }] }),
      ],
      EMPTY_DELTAS,
    );
    expect(out.rows).toEqual([]);
    expect(out.plan).toEqual([{ text: 'one', status: 'completed' }]);
  });

  describe('queued messages (THR-FR-22)', () => {
    it('marks a user row posted during a running turn until the next turn.started', () => {
      reset();
      const events = [
        ev('turn.started', {}),
        ev('message.user', { text: 'first' }),
        ev('message.user', { text: 'also this' }),
        ev('turn.completed', { status: 'done' }),
      ];
      expect(rowsOf(events).map((r) => r.kind === 'user' && r.queued)).toEqual([true, true]);
      const later = [...events, ev('turn.started', {})];
      expect(rowsOf(later).map((r) => r.kind === 'user' && r.queued)).toEqual([false, false]);
    });

    it('does not mark a message posted while idle', () => {
      reset();
      const rows = rowsOf([
        ev('turn.started', {}),
        ev('turn.completed', { status: 'done' }),
        ev('message.user', { text: 'new' }),
      ]);
      expect(rows[0]).toMatchObject({ queued: false });
    });

    it('marks the messages the console holds back', () => {
      reset();
      const events = [ev('message.user', { text: 'hello' })];
      const out = buildTimeline(events, EMPTY_DELTAS, [], { consoleQueued: new Set([1]) });
      expect(out.rows[0]).toMatchObject({ waitingForConsole: true });
      const later = (extra: ThreadEventV1) =>
        buildTimeline([...events, extra], EMPTY_DELTAS, [], { consoleQueued: new Set([1]) });
      // A turn in the console is what it waits for; the chat's own turn answers it.
      expect(later(ev('turn.started', {}, { origin: 'console' })).rows[0]).toMatchObject({
        waitingForConsole: true,
      });
      expect(later(ev('turn.started', {})).rows[0]).toMatchObject({ waitingForConsole: false });
    });
  });

  it('labels console-origin rows', () => {
    reset();
    const rows = rowsOf([
      ev('message.user', { text: 'typed in tmux' }, { origin: 'console' }),
      ev('message.agent', { msg_id: 'm', text: 'ok' }, { origin: 'console' }),
    ]);
    expect(rows.map((r) => r.inConsole)).toEqual([true, true]);
  });

  describe('a message sent from the chat', () => {
    const asked = (text: string) => ev('message.user', { text, by: 'user-1', refs: [] });
    const echo = (text: string, turn: string) =>
      ev('message.user', { text, attachments: [] }, { turn });
    const users = (events: ThreadEventV1[]) =>
      rowsOf(events).flatMap((r) => (r.kind === 'user' ? [r] : []));

    it('shows one row, not queued, when an old driver echoed it into its turn', () => {
      reset();
      const rows = users([
        asked('Fix the build'),
        ev('turn.started', {}, { turn: 'tu_1' }),
        echo('Fix the build', 'tu_1'),
        ev('message.agent', { msg_id: 'm1', text: 'Done' }, { turn: 'tu_1' }),
        ev('turn.completed', { status: 'done' }, { turn: 'tu_1' }),
      ]);
      expect(rows).toHaveLength(1);
      expect(rows[0]?.by).toBe('user-1');
      expect(rows[0]?.queued).toBe(false);
    });

    it('shows the entity references stored with the message', () => {
      reset();
      const rows = users([
        ev('message.user', { text: 'Review this', by: 'user-1', refs: ['T-205'] }),
        ev('turn.started', {}, { turn: 'tu_1' }),
        echo('Review this', 'tu_1'),
      ]);
      expect(rows).toHaveLength(1);
      expect(rows[0]?.attachments).toEqual([{ name: 'T-205' }]);
    });

    it('hides an echo even after many newer messages were sent', () => {
      reset();
      const many = Array.from({ length: 25 }, (_, i) => asked(`m${String(i)}`));
      const rows = users([...many, ev('turn.started', {}, { turn: 'tu_1' }), echo('m0', 'tu_1')]);
      expect(rows).toHaveLength(25);
    });

    it('keeps a console-typed prompt and a different text', () => {
      reset();
      const rows = users([
        asked('Fix the build'),
        ev('turn.started', {}, { turn: 'tu_1' }),
        ev(
          'message.user',
          { text: 'Fix the build', attachments: [] },
          { turn: 'tu_2', origin: 'console' },
        ),
        echo('Something else', 'tu_1'),
      ]);
      expect(rows).toHaveLength(3);
    });

    it('never leaves a row queued once its own turn has completed', () => {
      reset();
      const rows = users([
        ev('turn.started', {}, { turn: 'tu_1' }),
        echo('Unmatched echo', 'tu_1'),
        ev('turn.completed', { status: 'done' }, { turn: 'tu_1' }),
      ]);
      expect(rows).toHaveLength(1);
      expect(rows[0]?.queued).toBe(false);
    });

    it('still shows a message sent while a turn runs as queued until the next turn starts', () => {
      reset();
      const during = [
        asked('First'),
        ev('turn.started', {}, { turn: 'tu_1' }),
        echo('First', 'tu_1'),
        asked('Second'),
      ];
      expect(users(during).map((r) => [r.text, r.queued])).toEqual([
        ['First', false],
        ['Second', true],
      ]);
      const after = [...during, ev('turn.completed', { status: 'done' }, { turn: 'tu_1' })];
      expect(users(after).map((r) => r.queued)).toEqual([false, true]);
      const next = [...after, ev('turn.started', {}, { turn: 'tu_2' }), echo('Second', 'tu_2')];
      expect(users(next).map((r) => [r.text, r.queued])).toEqual([
        ['First', false],
        ['Second', false],
      ]);
    });
  });

  describe('approvals', () => {
    const view = (over: Partial<ApprovalView>): ApprovalView => ({
      id: 'ap-1',
      kind: 'tool',
      request: {},
      status: 'pending',
      requested_at: '2026-10-25T10:00:00.000Z',
      ...over,
    });
    it('is pending until resolved by an event', () => {
      reset();
      const requested = ev('approval.requested', {
        approval_id: 'ap-1',
        kind: 'tool',
        details: { tool: 'Bash', command: 'git push' },
      });
      expect(rowsOf([requested])).toMatchObject([
        { kind: 'approval', status: 'pending', tool: 'Bash' },
      ]);
      const resolved = ev('approval.resolved', {
        approval_id: 'ap-1',
        decision: 'deny',
        by: 'u2',
        message: 'No',
      });
      expect(rowsOf([requested, resolved])).toMatchObject([
        { status: 'resolved', decision: 'deny', decidedBy: 'u2', message: 'No' },
      ]);
    });

    it("does not mark the reply to a plan card queued: it is the plan's note", () => {
      reset();
      // The server's order: the person's reply is stored, then the driver resolves the plan with it.
      const events = [
        ev('turn.started', {}, { turn: 't1' }),
        ev(
          'approval.requested',
          { approval_id: 'ap-p', kind: 'plan', details: { plan_md: '1.' } },
          { turn: 't1' },
        ),
        ev('message.user', { text: 'Add tests first', by: 'u1' }),
        ev(
          'approval.resolved',
          { approval_id: 'ap-p', decision: 'deny', message: 'Add tests first' },
          { turn: 't1' },
        ),
        ev('turn.completed', { status: 'done' }, { turn: 't1' }),
      ];
      const queued = (rows: ReturnType<typeof rowsOf>) =>
        rows.flatMap((r) => (r.kind === 'user' ? [r.queued] : []));
      expect(queued(rowsOf(events))).toEqual([false]);
      // A second message while the plan is still pending is an ordinary queued message.
      reset();
      const more = rowsOf([
        ev('turn.started', {}, { turn: 't1' }),
        ev(
          'approval.requested',
          { approval_id: 'ap-p', kind: 'plan', details: {} },
          { turn: 't1' },
        ),
        ev('message.user', { text: 'note', by: 'u1' }),
        ev('message.user', { text: 'and then this', by: 'u1' }),
      ]);
      expect(queued(more)).toEqual([false, true]);
    });

    it("keeps the person's name when the driver echoes the decision without one", () => {
      reset();
      const rows = rowsOf([
        ev('approval.requested', { approval_id: 'ap-p', kind: 'plan', details: {} }),
        ev('approval.resolved', { approval_id: 'ap-p', decision: 'allow_once', by: 'u2' }),
        ev('approval.resolved', { approval_id: 'ap-p', decision: 'allow_once' }),
      ]);
      expect(rows).toMatchObject([{ status: 'resolved', decision: 'allow_once', decidedBy: 'u2' }]);
    });

    it('takes the status from the server view when the event has not arrived', () => {
      reset();
      const requested = ev('approval.requested', {
        approval_id: 'ap-1',
        kind: 'tool',
        details: {},
      });
      const rows = rowsOf(
        [requested],
        [view({ status: 'resolved', decision: 'allow_once', decided_by: 'u3' })],
      );
      expect(rows).toMatchObject([{ status: 'resolved', decision: 'allow_once', decidedBy: 'u3' }]);
    });
  });

  describe('system codes', () => {
    it('maps codes to cards', () => {
      expect(systemCard('egress.denied')).toBe('note');
      expect(systemCard('pr.linked')).toBe('pr');
      expect(systemCard('setup.failed')).toBe('error');
      expect(systemCard('thread.failed')).toBe('error');
      expect(systemCard('driver.switched')).toBe('note');
      expect(systemCard('whatever')).toBe('note');
    });

    it('renders capacity.waiting from resumes_at in the viewer time zone, else the server text', () => {
      reset();
      const iso = '2026-10-25T14:05:00.000Z';
      const [withTime] = rowsOf([
        ev('system', {
          code: 'capacity.waiting',
          text: 'Waiting for capacity; resumes at 00:00',
          resumes_at: iso,
        }),
      ]);
      expect(withTime).toMatchObject({
        text: `Waiting for capacity; resumes at ${clockTime(iso)}`,
      });
      const [plain] = rowsOf([
        ev('system', { code: 'capacity.waiting', text: 'Waiting for capacity; resumes at 00:00' }),
      ]);
      expect(plain).toMatchObject({ text: 'Waiting for capacity; resumes at 00:00' });
    });

    // OS5c-3 D4: the plumbing of the
    // switch and of the session is not drawn, in old history too; the events stay in the API.
    it.each([
      ['driver.switched', { to: 'console' }, 'Driver switched to console'],
      ['driver.switched', { to: 'none' }, 'Driver switched to none'],
      ['driver.switched', { to: 'chat' }, 'Console has the agent.'],
      ['driver.switch_requested', {}, 'Switching to the console.'],
      ['session.started', { session_id: 's-1' }, 'OpenCode session started'],
    ])('draws no row for %s %j', (code, extra, text) => {
      reset();
      const rows = rowsOf([
        ev('message.agent', { msg_id: 'm1', text: 'Before' }),
        ev('system', { code, text, ...extra }, { origin: 'system' }),
        ev('message.agent', { msg_id: 'm2', text: 'After' }),
      ]);
      expect(rows.map((r) => r.kind)).toEqual(['agent', 'agent']);
    });

    it('keeps a failed switch, other errors and the other notes', () => {
      reset();
      const rows = rowsOf([
        ev('system', {
          code: 'driver.switch.failed',
          text: 'Could not switch to console: console switch not available. Chat keeps the agent.',
        }),
        ev('system', { code: 'error', text: 'The agent stopped' }),
        ev('system', { code: 'session.restarted', text: 'Session restarted' }),
        ev('system', { code: 'console.unsent', text: 'Not sent from the console' }),
      ]);
      expect(rows.map((r) => (r.kind === 'system' ? [r.code, r.card] : r.kind))).toEqual([
        ['driver.switch.failed', 'error'],
        ['error', 'error'],
        ['session.restarted', 'note'],
        ['console.unsent', 'note'],
      ]);
    });

    it('carries the author of a message typed in the console, as the server fills it (D6)', () => {
      reset();
      const [typed, unknown] = rowsOf([
        ev('message.user', { text: 'Add a test', by: 'u-owner' }, { origin: 'console' }),
        ev('message.user', { text: 'Older', by: undefined }, { origin: 'console' }),
      ]);
      expect(typed).toMatchObject({ kind: 'user', inConsole: true, by: 'u-owner' });
      expect(unknown).toMatchObject({ kind: 'user', inConsole: true, by: undefined });
    });

    it('does not draw preview.opened from a system event', () => {
      reset();
      expect(rowsOf([ev('system', { code: 'preview.opened', text: 'x', port: 1 })])).toEqual([]);
    });

    it('places previews from another source by time', () => {
      reset();
      const events = [
        ev('message.agent', { msg_id: 'a', text: '1' }),
        ev('message.agent', { msg_id: 'b', text: '2' }),
      ];
      const out = buildTimeline(events, EMPTY_DELTAS, [], {
        previews: [{ port: 5173, at: events[0]?.at ?? '' }],
      });
      expect(out.rows.map((r) => r.kind)).toEqual(['agent', 'preview', 'agent']);
    });
  });

  describe('deltas', () => {
    const delta = (offset: number, data: unknown) => ({
      offset,
      data: { v: 1, thread: 'TH-1', origin: 'chat', at: '', ...(data as object) },
    });
    it('shows a streaming partial at the end and drops it when message.agent arrives', () => {
      reset();
      const deltas = reduceDeltas([
        delta(1, { kind: 'message.agent.delta', data: { msg_id: 'm9', text: 'Hel' } }),
        delta(2, { kind: 'message.agent.delta', data: { msg_id: 'm9', text: 'lo' } }),
      ]);
      const events = [ev('message.user', { text: 'hi' })];
      const rows = buildTimeline(events, deltas).rows;
      expect(rows.map((r) => r.kind)).toEqual(['user', 'agent']);
      expect(rows[1]).toMatchObject({ partial: true, text: 'Hello' });
      const final = [...events, ev('message.agent', { msg_id: 'm9', text: 'Hello there' })];
      const done = buildTimeline(final, deltas).rows;
      expect(done).toHaveLength(2);
      expect(done[1]).toMatchObject({ partial: false, text: 'Hello there' });
    });

    it('shows live tool output until the tool completes', () => {
      reset();
      const deltas = reduceDeltas([
        delta(1, { kind: 'tool.output.delta', data: { call_id: 'c', chunk: 'one\n' } }),
        delta(2, { kind: 'tool.output.delta', data: { call_id: 'c', chunk: 'two\n' } }),
      ]);
      const started = ev('tool.started', {
        call_id: 'c',
        family: 'shell',
        name: 'Bash',
        input: {},
      });
      expect(buildTimeline([started], deltas).rows[0]).toMatchObject({
        status: 'running',
        liveOutput: 'one\ntwo\n',
      });
      const done = buildTimeline(
        [started, ev('tool.completed', { call_id: 'c', status: 'ok', output: 'one\ntwo\n' })],
        deltas,
      ).rows[0];
      expect(done).toMatchObject({ status: 'ok', liveOutput: undefined });
    });
  });
});

describe('toolCall', () => {
  it('shows the command only for the shell family', () => {
    expect(toolCall('shell', 'Bash', { command: 'go test ./... -run X\nmore' })).toBe(
      'go test ./... -run X',
    );
  });

  it('shows the file path only for the edit family', () => {
    expect(toolCall('edit', 'Edit', { file_path: 'internal/gate/comment.go' })).toBe(
      'internal/gate/comment.go',
    );
    expect(toolCall('edit', 'Edit', { path: 'a.go' })).toBe('a.go');
  });

  it('writes an mcp tool as name(args)', () => {
    expect(toolCall('mcp', 'experiments.get', { key: 'AB-14' })).toBe('experiments.get("AB-14")');
    expect(
      toolCall('mcp', 'web.query', { page: '/pricing', metric: 'visitors', range: '28d' }),
    ).toBe('web.query(page="/pricing", metric="visitors", range="28d")');
    expect(
      toolCall('mcp', 'meetings.search', { query: 'quality check', company: 'Northwind' }),
    ).toBe('meetings.search("quality check", company="Northwind")');
    expect(toolCall('mcp', 'crm.cards', {})).toBe('crm.cards()');
  });

  it('keeps the name and the summary for other families', () => {
    expect(toolCall('read', 'Read', { file_path: 'a.go' })).toBe('Read a.go');
  });
});

describe('inputSummary and mergeEvents', () => {
  it('summarises an input on one line', () => {
    expect(inputSummary({ command: 'go test ./...' })).toBe('go test ./...');
    expect(inputSummary({ pattern: 'TODO', path: 'src/' })).toBe('TODO src/');
    expect(inputSummary({ other: 7 })).toBe('7');
    expect(inputSummary(null)).toBe('');
    expect(inputSummary({ command: 'x'.repeat(300) }).length).toBe(120);
  });

  it('merges by seq, keeps the first copy and sorts', () => {
    reset();
    const a = ev('reasoning', { summary: 'a' });
    const b = ev('reasoning', { summary: 'b' });
    expect(mergeEvents([b], [a, b]).map((e) => e.seq)).toEqual([1, 2]);
  });
});

describe('subagents', () => {
  const start = (extra: Partial<ThreadEventV1> = {}) =>
    ev(
      'tool.started',
      {
        call_id: 'sub1',
        family: 'subagent',
        name: 'Agent',
        input: {
          description: 'Map the gate renderer',
          prompt: 'Find where the PR comment is built.\nReport the file.',
          subagent_type: 'Explore',
        },
      },
      extra,
    );
  const inside = (kind: string, data: unknown) => ev(kind, data, { parent: 'sub1' });
  const sub = (events: ThreadEventV1[], options = {}, approvals: ApprovalView[] = []) =>
    buildTimeline(events, EMPTY_DELTAS, approvals, options).rows.filter(
      (r): r is SubagentRow => r.kind === 'subagent',
    );

  it('makes one subagent row instead of a tool card and hides what is inside it', () => {
    reset();
    const { rows, plan } = buildTimeline(
      [
        ev('plan.updated', { items: [{ text: 'Main plan', status: 'pending' }] }),
        start(),
        inside('message.agent', { msg_id: 'm9', text: 'Inner thoughts' }),
        inside('tool.started', {
          call_id: 'inner',
          family: 'shell',
          name: 'Bash',
          input: { command: 'grep -rn gate .' },
        }),
        inside('tool.completed', { call_id: 'inner', status: 'ok', output: 'x' }),
        inside('file.changed', { path: 'inner.go', change: 'created' }),
        inside('plan.updated', { items: [{ text: 'Inner plan', status: 'pending' }] }),
        ev('tool.completed', { call_id: 'sub1', status: 'ok', output: 'Report' }),
      ],
      EMPTY_DELTAS,
    );
    expect(rows.map((r) => r.kind)).toEqual(['subagent']);
    expect(plan).toEqual([{ text: 'Main plan', status: 'pending' }]);
    const row = rows[0] as SubagentRow;
    expect(row).toMatchObject({
      callId: 'sub1',
      kind: 'subagent',
      subagentKind: 'Explore',
      title: 'Map the gate renderer',
      prompt: 'Find where the PR comment is built.\nReport the file.',
      state: 'done',
      output: 'Report',
    });
    expect(row.startedAt).toBe('2026-10-25T10:00:02.000Z');
    expect(row.finishedAt).toBeDefined();
  });

  it('names the row from the description, else the first prompt line, else the kind', () => {
    reset();
    const mk = (input: unknown) =>
      sub([ev('tool.started', { call_id: 'a', family: 'subagent', name: 'Task', input })])[0];
    expect(mk({ description: 'D', prompt: 'P', subagent_type: 'K' })).toMatchObject({
      title: 'D',
      subagentKind: 'K',
    });
    expect(mk({ prompt: 'First line\nsecond' })).toMatchObject({
      title: 'First line',
      subagentKind: 'Task',
    });
    expect(mk({})).toMatchObject({ title: 'Task', subagentKind: 'Task' });
  });

  it('derives running, done, failed and waiting from the events', () => {
    reset();
    expect(sub([start()])[0]?.state).toBe('running');
    reset();
    expect(sub([start(), ev('tool.completed', { call_id: 'sub1', status: 'ok' })])[0]?.state).toBe(
      'done',
    );
    reset();
    expect(
      sub([start(), ev('tool.completed', { call_id: 'sub1', status: 'error' })])[0]?.state,
    ).toBe('failed');
    reset();
    const asking = [
      start(),
      inside('approval.requested', {
        approval_id: 'ap1',
        kind: 'tool',
        details: { tool: 'Bash', command: 'rm -rf build' },
      }),
    ];
    const waiting = sub(asking)[0];
    expect(waiting?.state).toBe('waiting');
    expect(waiting?.approvals.map((a) => a.approvalId)).toEqual(['ap1']);
    // Answered: back to running, and the answer is on the approval.
    const answered = sub([
      ...asking,
      ev('approval.resolved', { approval_id: 'ap1', decision: 'allow_once', by: 'u1' }),
    ])[0];
    expect(answered?.state).toBe('running');
    expect(answered?.approvals[0]?.status).toBe('resolved');
  });

  it('waits on an approval the server lists for the subagent', () => {
    reset();
    const view = {
      id: 'ap1',
      kind: 'tool',
      status: 'pending',
      subagent: 'sub1',
      requested_at: '2026-10-25T10:00:05.000Z',
      request: {},
    } as ApprovalView;
    expect(sub([start()], {}, [view])[0]?.state).toBe('waiting');
    expect(sub([start()], {}, [{ ...view, status: 'resolved' }])[0]?.state).toBe('running');
  });

  it('lets the server status win when the thread lists the subagent', () => {
    reset();
    const events = [start(), ev('tool.completed', { call_id: 'sub1', status: 'ok' })];
    const row = sub(events, {
      subagents: [
        {
          id: 'sub1',
          kind: 'Explore',
          title: 'Map',
          status: 'stopped',
          started_at: '2026-10-25T09:00:00.000Z',
          finished_at: '2026-10-25T09:00:41.000Z',
        },
      ],
    })[0];
    expect(row).toMatchObject({
      state: 'stopped',
      startedAt: '2026-10-25T09:00:00.000Z',
      finishedAt: '2026-10-25T09:00:41.000Z',
    });
  });

  it('stops a subagent still running when its turn ends without done, as the server does', () => {
    reset();
    const interrupted = [start(), ev('turn.completed', { status: 'interrupted' })];
    expect(sub(interrupted)[0]?.state).toBe('stopped');
    reset();
    expect(sub([start(), ev('turn.completed', { status: 'failed' })])[0]?.state).toBe('stopped');
    reset();
    // One that reported first keeps its end.
    expect(
      sub([
        start(),
        ev('tool.completed', { call_id: 'sub1', status: 'ok' }),
        ev('turn.completed', { status: 'interrupted' }),
      ])[0]?.state,
    ).toBe('done');
  });

  // The thread lists at most 20 subagents, waiting and running first, then the latest.
  const listing = (
    events: ThreadEventV1[],
    ids: string[],
    status: SubagentView['status'],
  ): SubagentView[] =>
    ids.reverse().map((id) => ({
      id,
      kind: 'Explore',
      title: id,
      status,
      started_at:
        events.find(
          (e) => e.kind === 'tool.started' && (e.data as { call_id: string }).call_id === id,
        )?.at ?? '',
      finished_at: status === 'running' ? null : '2026-10-25T10:02:00.000Z',
    }));
  const newer = (n: number, done: boolean) =>
    Array.from({ length: n }, (_, i) => [
      ev('tool.started', {
        call_id: `n${String(i)}`,
        family: 'subagent',
        name: 'Agent',
        input: { description: `Newer ${String(i)}` },
      }),
      ...(done ? [ev('tool.completed', { call_id: `n${String(i)}`, status: 'ok' })] : []),
    ]).flat();
  const ids = Array.from({ length: 20 }, (_, i) => `n${String(i)}`);

  it('shows an interrupted subagent stopped once twenty newer ones push it off the list', () => {
    reset();
    const events = [
      start(),
      ev('turn.completed', { status: 'interrupted' }),
      ev('turn.started', {}),
      ...newer(20, false),
    ];
    const rows = sub(events, {
      subagents: listing(events, [...ids], 'running'),
      subagentCount: 21,
    });
    expect(rows.find((r) => r.callId === 'sub1')?.state).toBe('stopped');
    expect(rows.filter((r) => r.state === 'running')).toHaveLength(20);
  });

  it('reads a subagent the full list leaves out as ended, and a newer one as running', () => {
    reset();
    // The thread lists twenty ended subagents, newer than `sub1`, out of 21: `sub1` has ended
    // too (a new sandbox generation stopped it), though its events never said so.
    const events = [start(), ...newer(20, true)];
    const ended = listing(events, [...ids], 'done');
    const rows = sub(events, { subagents: ended, subagentCount: 21 });
    expect(rows.find((r) => r.callId === 'sub1')?.state).toBe('stopped');
    // One started after the list was read is not judged by it.
    const late = ev('tool.started', {
      call_id: 'late',
      family: 'subagent',
      name: 'Agent',
      input: { description: 'Late' },
    });
    const withLate = sub([...events, late], { subagents: ended, subagentCount: 21 });
    expect(withLate.find((r) => r.callId === 'late')?.state).toBe('running');
    // A list that is not full says nothing about what it leaves out.
    expect(sub(events, { subagents: ended, subagentCount: 20 })[0]?.state).toBe('running');
  });

  it('keeps a subagent’s streaming text out of the main chat, and in its own view', () => {
    reset();
    const delta = (offset: number, msgId: string, text: string, parent?: string) => ({
      offset,
      data: {
        v: 1,
        thread: 'TH-1',
        origin: 'chat',
        at: '',
        kind: 'message.agent.delta',
        data: { msg_id: msgId, text },
        ...(parent ? { parent } : {}),
      },
    });
    const deltas = reduceDeltas([
      delta(1, 'main', 'I will look'),
      delta(2, 'inner', 'Grepping', 'sub1'),
      delta(3, 'main', ' around.'),
      delta(4, 'inner', ' the renderer', 'sub1'),
    ]);
    const partials = (scope?: string) =>
      buildTimeline([start()], deltas, [], scope ? { scope } : {})
        .rows.filter((r) => r.kind === 'agent')
        .map((r) => r.text);
    expect(partials()).toEqual(['I will look around.']);
    expect(partials('sub1')).toEqual(['Grepping the renderer']);
  });

  it('lets a pending approval make a subagent the thread lists as running wait', () => {
    reset();
    const events = [
      start(),
      inside('approval.requested', { approval_id: 'ap1', kind: 'tool', details: { tool: 'Bash' } }),
    ];
    const listed: SubagentView = {
      id: 'sub1',
      kind: 'Explore',
      title: 'Map',
      status: 'running',
      started_at: '2026-10-25T10:00:01.000Z',
      finished_at: null,
    };
    expect(sub(events, { subagents: [listed] })[0]?.state).toBe('waiting');
    // An ended one stays ended.
    expect(sub(events, { subagents: [{ ...listed, status: 'stopped' }] })[0]?.state).toBe(
      'stopped',
    );
  });

  it('shows an approval whose subagent has no card here as an ordinary approval', () => {
    reset();
    const rows = buildTimeline(
      [
        ev('message.agent', { msg_id: 'm1', text: 'Working' }),
        ev(
          'approval.requested',
          { approval_id: 'ap9', kind: 'tool', details: { tool: 'Bash' } },
          { parent: 'unseen' },
        ),
      ],
      EMPTY_DELTAS,
    ).rows;
    expect(rows.map((r) => r.kind)).toEqual(['agent', 'approval']);
  });

  it('finds a nested subagent’s call in the scope of the subagent that started it', () => {
    reset();
    const events = [
      start(),
      ev(
        'tool.started',
        {
          call_id: 'inner',
          family: 'subagent',
          name: 'Agent',
          input: { description: 'Inner survey', prompt: 'Look deeper' },
        },
        { parent: 'sub1' },
      ),
      inside('tool.completed', { call_id: 'inner', status: 'ok', output: 'Inner report' }),
    ];
    expect(subagentCall(events, [], {}, 'inner')).toMatchObject({
      title: 'Inner survey',
      prompt: 'Look deeper',
      state: 'done',
      output: 'Inner report',
    });
    expect(subagentCall(events, [], {}, 'sub1')).toMatchObject({ title: 'Map the gate renderer' });
    expect(subagentCall(events, [], {}, 'nope')).toBeUndefined();
  });

  it('treats the events of one subagent as top-level when it is the scope', () => {
    reset();
    const { rows, plan } = buildTimeline(
      [
        start(),
        inside('tool.started', {
          call_id: 'inner',
          family: 'shell',
          name: 'Bash',
          input: { command: 'ls' },
        }),
        inside('plan.updated', { items: [{ text: 'Inner plan', status: 'pending' }] }),
        ev('tool.completed', { call_id: 'sub1', status: 'ok', output: 'Report' }),
      ],
      EMPTY_DELTAS,
      [],
      { scope: 'sub1' },
    );
    expect(rows.map((r) => r.kind)).toEqual(['tool']);
    expect(plan).toEqual([{ text: 'Inner plan', status: 'pending' }]);
  });
});
