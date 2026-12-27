import { describe, expect, it } from 'vitest';
import { buildMessage, type MessageDefaults } from './message.ts';
import { UUID_RE } from './uuid.ts';

const defaults: MessageDefaults = {
  library: { name: '@wrapt/analytics-core', version: '1.2.3' },
  harness: { source: 'server', release: 'r1', environment: 'staging', namespace: 'app' },
};
const fixed = { now: () => Date.parse('2026-10-26T10:00:00.123Z') };

describe('buildMessage', () => {
  it('stamps messageId (UUIDv7) and timestamp when absent', () => {
    const m = buildMessage(
      'track',
      { userId: 'u1', event: 'signup', properties: { plan: 'pro' } },
      defaults,
      fixed,
    );
    expect(m.messageId).toMatch(UUID_RE);
    expect(m.messageId[14]).toBe('7');
    expect(m.timestamp).toBe('2026-10-26T10:00:00.123Z');
    expect(m).toMatchObject({
      type: 'track',
      userId: 'u1',
      event: 'signup',
      properties: { plan: 'pro' },
    });
  });

  it('keeps explicit messageId and timestamp verbatim', () => {
    const m = buildMessage(
      'track',
      { userId: 'u1', event: 'e', messageId: 'my-id', timestamp: '2026-01-01T00:00:00.000Z' },
      defaults,
      fixed,
    );
    expect(m.messageId).toBe('my-id');
    expect(m.timestamp).toBe('2026-01-01T00:00:00.000Z');
  });

  it('serialises Date and epoch-ms timestamps to ISO-8601 UTC', () => {
    const d = new Date('2026-02-03T04:05:06.789Z');
    expect(
      buildMessage('track', { userId: 'u', event: 'e', timestamp: d }, defaults).timestamp,
    ).toBe('2026-02-03T04:05:06.789Z');
    expect(
      buildMessage('track', { userId: 'u', event: 'e', timestamp: d.getTime() }, defaults)
        .timestamp,
    ).toBe('2026-02-03T04:05:06.789Z');
  });

  it('sets library and wrapt defaults, source server', () => {
    const m = buildMessage('page', { userId: 'u', name: 'Home' }, defaults, fixed);
    expect(m.context).toEqual({
      library: { name: '@wrapt/analytics-core', version: '1.2.3' },
      harness: { source: 'server', release: 'r1', environment: 'staging', namespace: 'app' },
    });
    expect(m).toMatchObject({ type: 'page', name: 'Home' });
  });

  it('merges context in the order defaults < groups < call context < consent', () => {
    const m = buildMessage(
      'track',
      {
        userId: 'u',
        event: 'e',
        context: {
          groupId: 'call-group',
          groups: { team: 't2' },
          harness: { source: 'server', debug: true },
          consent: { analytics: 'denied' },
          page: { path: '/x' },
        },
        consent: { analytics: 'granted', ad_storage: 'denied' },
      },
      {
        ...defaults,
        context: { page: { path: '/default' }, locale: 'en' },
        groups: { groupId: 'mem-group', groups: { account: 'mem-group', team: 't1' } },
      },
      fixed,
    );
    expect(m.context).toEqual({
      locale: 'en',
      page: { path: '/x' },
      groupId: 'call-group',
      groups: { account: 'mem-group', team: 't2' },
      harness: {
        source: 'server',
        release: 'r1',
        environment: 'staging',
        namespace: 'app',
        debug: true,
      },
      consent: { analytics: 'granted', ad_storage: 'denied' },
      library: { name: '@wrapt/analytics-core', version: '1.2.3' },
    });
  });

  it('applies group memory when the call context has no groupId', () => {
    const m = buildMessage(
      'track',
      { userId: 'u', event: 'e' },
      { ...defaults, groups: { groupId: 'acme', groups: { account: 'acme' } } },
      fixed,
    );
    expect(m.context).toMatchObject({ groupId: 'acme', groups: { account: 'acme' } });
  });

  it('builds identify, group and alias payloads', () => {
    expect(
      buildMessage('identify', { userId: 'u', traits: { plan: 'pro' } }, defaults, fixed),
    ).toMatchObject({
      type: 'identify',
      traits: { plan: 'pro' },
    });
    const g = buildMessage(
      'group',
      { userId: 'u', groupId: 'acme', traits: { name: 'Acme' } },
      defaults,
      fixed,
    );
    expect(g).toMatchObject({ type: 'group', groupId: 'acme', traits: { name: 'Acme' } });
    expect(g.context).toMatchObject({ groupId: 'acme', groups: { account: 'acme' } });
    const t = buildMessage(
      'group',
      { userId: 'u', groupId: 'core', type: 'team' },
      defaults,
      fixed,
    );
    expect(t.context).toMatchObject({ groups: { team: 'core' } });
    expect((t.context as { groupId?: string }).groupId).toBeUndefined();
    expect(
      buildMessage('alias', { userId: 'new', previousId: 'old' }, defaults, fixed),
    ).toMatchObject({
      type: 'alias',
      userId: 'new',
      previousId: 'old',
    });
  });

  it('omits undefined fields from the message', () => {
    const m = buildMessage('track', { userId: 'u', event: 'e' }, defaults, fixed);
    expect('anonymousId' in m).toBe(false);
    expect('properties' in m).toBe(false);
    expect(JSON.parse(JSON.stringify(m))).toEqual(m);
  });

  it('requires an identity and the type-specific fields', () => {
    expect(() => buildMessage('track', { event: 'e' }, defaults)).toThrow(/userId or anonymousId/);
    expect(() => buildMessage('track', { userId: 'u' }, defaults)).toThrow(/event/);
    expect(() => buildMessage('group', { userId: 'u' }, defaults)).toThrow(/groupId/);
    expect(() => buildMessage('alias', { userId: 'u' }, defaults)).toThrow(/previousId/);
  });

  it('builds an identity-less message only with allowAnonymous', () => {
    expect(() => buildMessage('track', { event: 'e' }, defaults, fixed)).toThrow();
    const m = buildMessage('track', { event: 'e' }, defaults, { ...fixed, allowAnonymous: true });
    expect(m.anonymousId).toBeUndefined();
    expect(m.userId).toBeUndefined();
  });
});
