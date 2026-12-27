import { describe, expect, it } from 'vitest';
import { EMPTY_DELTAS, reduceDeltas } from './deltas';

const msg = (offset: number, text: string, id = 'msg-1') => ({
  offset,
  data: {
    v: 1,
    thread: 'TH-1',
    origin: 'chat',
    kind: 'message.agent.delta',
    at: '2026-10-25T10:00:00.000Z',
    data: { msg_id: id, text },
  },
});
const tool = (offset: number, chunk: string, id = 'call-1') => ({
  offset,
  data: {
    v: 1,
    thread: 'TH-1',
    origin: 'chat',
    kind: 'tool.output.delta',
    at: '2026-10-25T10:00:00.000Z',
    data: { call_id: id, chunk },
  },
});

describe('the delta reducer', () => {
  it('starts empty', () => {
    expect(reduceDeltas([]).messages.size).toBe(0);
    expect(EMPTY_DELTAS.tools.size).toBe(0);
  });

  it('remembers which subagent streamed a message (TC7)', () => {
    const child = msg(2, 'Inner', 'msg-2');
    (child.data as { parent?: string }).parent = 'toolu_sub';
    const out = reduceDeltas([msg(1, 'Main'), child]);
    expect(out.messages.get('msg-2')).toBe('Inner');
    expect(out.parents.get('msg-2')).toBe('toolu_sub');
    expect(out.parents.has('msg-1')).toBe(false);
  });

  describe('incremental', () => {
    it('appends several chunks into the full text', () => {
      const out = reduceDeltas([msg(1, 'I will '), msg(2, 'add the '), msg(3, 'check.')]);
      expect(out.messages.get('msg-1')).toBe('I will add the check.');
    });

    it('applies chunks in offset order when they arrive out of order, and counts a repeat once', () => {
      const out = reduceDeltas([
        msg(3, 'check.'),
        msg(1, 'I will '),
        msg(2, 'add the '),
        msg(2, 'add the '),
      ]);
      expect(out.messages.get('msg-1')).toBe('I will add the check.');
    });

    it('keeps messages and tool calls apart', () => {
      const out = reduceDeltas([
        msg(1, 'a', 'm1'),
        tool(2, 'line 1\n'),
        msg(3, 'b', 'm2'),
        tool(4, 'line 2\n'),
        msg(5, 'c', 'm1'),
      ]);
      expect(out.messages.get('m1')).toBe('ac');
      expect(out.messages.get('m2')).toBe('b');
      expect(out.tools.get('call-1')).toBe('line 1\nline 2\n');
    });

    it('shows what arrived to a late subscriber that missed the first chunks', () => {
      expect(reduceDeltas([msg(7, 'the tail')]).messages.get('msg-1')).toBe('the tail');
    });
  });

  it('ignores chunks that are not deltas', () => {
    const out = reduceDeltas([
      { offset: 1, data: null },
      { offset: 2, data: 'text' },
      { offset: 3, data: { kind: 'other', data: {} } },
      { offset: 4, data: { kind: 'message.agent.delta' } },
    ]);
    expect(out.messages.size + out.tools.size).toBe(0);
  });
});
