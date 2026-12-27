import { describe, expect, it } from 'vitest';
import type { ThreadEventV1 } from '../types';
import { belongsToSubagent } from './use-subagent-events';

const ev = (kind: string, data: unknown, parent?: string): ThreadEventV1 =>
  ({
    v: 1,
    thread: 'TH-1',
    seq: 1,
    at: '2026-12-04T10:00:00.000Z',
    origin: 'chat',
    kind,
    data,
    ...(parent ? { parent } : {}),
  }) as ThreadEventV1;

describe('belongsToSubagent', () => {
  it('keeps what the subagent produced and the two events of its own call', () => {
    expect(belongsToSubagent(ev('reasoning', {}, 'sub1'), 'sub1')).toBe(true);
    expect(belongsToSubagent(ev('tool.started', { call_id: 'sub1' }), 'sub1')).toBe(true);
    expect(belongsToSubagent(ev('tool.completed', { call_id: 'sub1' }), 'sub1')).toBe(true);
    expect(belongsToSubagent(ev('reasoning', {}), 'sub1')).toBe(false);
    expect(belongsToSubagent(ev('reasoning', {}, 'other'), 'sub1')).toBe(false);
  });

  it('keeps the own call of a subagent another subagent started', () => {
    expect(belongsToSubagent(ev('tool.started', { call_id: 'inner' }, 'outer'), 'inner')).toBe(
      true,
    );
    expect(belongsToSubagent(ev('tool.completed', { call_id: 'inner' }, 'outer'), 'inner')).toBe(
      true,
    );
    expect(belongsToSubagent(ev('tool.started', { call_id: 'x' }, 'outer'), 'inner')).toBe(false);
  });
});
