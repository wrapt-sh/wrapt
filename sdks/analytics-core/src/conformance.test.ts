import { describe, expect, it } from 'vitest';
import { loadServerVectors, matchMessages, type ServerVector } from '@wrapt/analytics-conformance';
import { MAX_MESSAGE_BYTES, byteLength, splitIntoRequests } from './limits.ts';
import { GroupMemory } from './lru.ts';
import { buildMessage, type CallInput, type MessageDefaults } from './message.ts';
import type { WraptContext, Message } from './wire.ts';

/** Plays a vector through the core builders the way a server SDK does. */
function play(v: ServerVector): { delivered: Message[]; dropped: number } {
  const wrapt: WraptContext = { source: 'server' };
  for (const k of ['release', 'environment', 'namespace'] as const) {
    const val = v.config[k];
    if (val !== undefined) wrapt[k] = val;
  }
  const base: MessageDefaults = {
    library: { name: '@wrapt/analytics-core', version: '0.0.0' },
    harness: wrapt,
  };
  const configGroups = v.config.groups;
  const memory = new GroupMemory(10_000);
  const built: Message[] = [];
  for (const call of v.calls) {
    const input = call.args as CallInput;
    const remembered = memory.lookup(input);
    const groups = configGroups
      ? {
          ...(configGroups.account !== undefined ? { groupId: configGroups.account } : {}),
          groups: { ...configGroups, ...remembered?.groups },
          ...(remembered?.groupId !== undefined ? { groupId: remembered.groupId } : {}),
        }
      : remembered;
    const m = buildMessage(call.method, input, { ...base, groups });
    if (call.method === 'group' && input.groupId) {
      memory.remember(input, input.type ?? 'account', input.groupId);
    }
    built.push(m);
  }
  const { requests, dropped } = splitIntoRequests(built, {
    maxBytes: 512 * 1024,
    maxCount: 2500,
    envelopeBytes: 40,
  });
  return { delivered: requests.flat(), dropped: dropped.length };
}

describe('server conformance vectors through the core builders', () => {
  const vectors = loadServerVectors('core');
  it('finds the vectors', () => {
    expect(vectors.length).toBeGreaterThanOrEqual(10);
  });
  for (const v of vectors) {
    it(`${v.name} (${v.file})`, () => {
      const { delivered, dropped } = play(v);
      // the wire form is what the receiver sees
      const wire = JSON.parse(JSON.stringify(delivered)) as unknown[];
      const r = matchMessages(wire, v.expect.messages);
      expect(r.ok ? 'ok' : r.message).toBe('ok');
      expect(dropped).toBe(v.expect.dropped ?? 0);
    });
  }
  it('the oversized vector really exceeds the message limit', () => {
    const v = vectors.find((x) => x.name === 'oversized-dropped');
    expect(v).toBeDefined();
    const first = v?.calls[0]?.args as CallInput;
    expect(byteLength(JSON.stringify(first))).toBeGreaterThan(MAX_MESSAGE_BYTES);
  });
});
