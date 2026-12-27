import { describe, expect, it } from 'vitest';
import {
  CLOSE_AUTH_ENDED,
  CLOSE_RESTART,
  CLOSE_SLOW_CONSUMER,
  parseServerFrame,
  parseServerFrameResult,
} from './protocol.ts';

// The examples of ADR-0005, verbatim.
const examples = {
  welcome: `{"t":"welcome","session":"…","server_version":"2026.10.20+def456","min_client_version":"2026.10.14","feed_seq":184223}`,
  change: `{"t":"change","subs":["s1","s2"],"ref":"T-205","event_type":"tasks.task.updated","op":"updated",
 "version":13,"fields":["status"],"actor":{"type":"agent","user_id":"…","agent":{"kind":"thread","ref":"TH-1"}},
 "at":"2026-10-20T13:06:11.402Z","feed_seq":184224,"event_id":"…","causation_id":"…","client_key":"01JB…"}`,
  notify: `{"t":"notify","sub":"s6","kind":"inbox.item.created","ref":"T-205","id":"…"}`,
  chunk: `{"t":"chunk","sub":"s4","offset":5121,"data":{"kind":"message","role":"assistant","text":"Looking at the diff…"}}`,
  gap: `{"t":"gap","sub":"s4","from":5121,"to":5300}`,
  presence: `{"t":"presence","location":"T-205","users":[{"user_id":"…","state":"editing"}]}`,
  resync: `{"t":"resync","subs":["s2"],"reason":"acl_changed"}`,
  system: `{"t":"system","kind":"release","server_version":"2026.10.21+0a1b2c","min_client_version":"2026.10.21"}`,
  reconnect: `{"t":"reconnect","after_ms":2300}`,
  error: `{"t":"error","sub":"s5","code":"forbidden"}`,
  pong: `{"t":"pong"}`,
};

describe('parseServerFrame', () => {
  it.each(Object.entries(examples))('accepts the ADR-0005 %s example verbatim', (t, text) => {
    const frame = parseServerFrame(text);
    expect(frame).not.toBeNull();
    expect(frame?.t).toBe(t);
  });

  it('keeps every field of change', () => {
    const f = parseServerFrame(examples.change);
    expect(f).toMatchObject({
      t: 'change',
      subs: ['s1', 's2'],
      ref: 'T-205',
      event_type: 'tasks.task.updated',
      op: 'updated',
      version: 13,
      fields: ['status'],
      actor: { type: 'agent', agent: { kind: 'thread', ref: 'TH-1' } },
      feed_seq: 184224,
      client_key: '01JB…',
    });
  });

  it('keeps inline data of a change', () => {
    const f = parseServerFrame(
      '{"t":"change","subs":["s1"],"ref":"T-1","event_type":"tasks.task.updated","op":"updated","version":2,"feed_seq":5,"data":{"title":"x"}}',
    );
    expect(f).toMatchObject({ t: 'change', data: { title: 'x' } });
  });

  it('accepts a resync without subs and a maintenance system frame', () => {
    expect(parseServerFrame('{"t":"resync","reason":"resume_too_old"}')).toEqual({
      t: 'resync',
      reason: 'resume_too_old',
    });
    expect(
      parseServerFrame('{"t":"system","kind":"maintenance","read_only":true,"message":"Upgrade"}'),
    ).toEqual({ t: 'system', kind: 'maintenance', read_only: true, message: 'Upgrade' });
  });

  it('accepts the move system frame and rejects one without a state', () => {
    expect(parseServerFrame('{"t":"system","kind":"move","state":"moving"}')).toEqual({
      t: 'system',
      kind: 'move',
      state: 'moving',
    });
    expect(
      parseServerFrame(
        '{"t":"system","kind":"move","state":"moved","moved_to":"https://wrapt.example"}',
      ),
    ).toEqual({ t: 'system', kind: 'move', state: 'moved', moved_to: 'https://wrapt.example' });
    expect(parseServerFrame('{"t":"system","kind":"move"}')).toBeNull();
  });

  it('ignores unknown frame types and unknown system kinds', () => {
    expect(parseServerFrame('{"t":"future","x":1}')).toBeNull();
    expect(parseServerFrame('{"t":"system","kind":"other"}')).toBeNull();
    expect(parseServerFrameResult('{"t":"future"}')).toEqual({ ok: false, reason: 'unknown' });
  });

  it.each([
    ['not json', 'nope'],
    ['an array', '[1]'],
    ['a string', '"x"'],
    ['missing t', '{"after_ms":5}'],
    ['t not a string', '{"t":5}'],
    ['reconnect with a string after_ms', '{"t":"reconnect","after_ms":"5"}'],
    [
      'change without feed_seq',
      '{"t":"change","subs":["s1"],"ref":"T-1","event_type":"a.b","op":"updated"}',
    ],
    [
      'change with subs of numbers',
      '{"t":"change","subs":[1],"ref":"T-1","event_type":"a.b","op":"updated","feed_seq":1}',
    ],
    ['chunk with a string offset', '{"t":"chunk","sub":"s1","offset":"5","data":1}'],
    ['gap without to', '{"t":"gap","sub":"s1","from":1}'],
    [
      'welcome without feed_seq',
      '{"t":"welcome","session":"a","server_version":"b","min_client_version":"c"}',
    ],
    ['error without code', '{"t":"error","sub":"s1"}'],
    ['resync with subs of numbers', '{"t":"resync","subs":[1],"reason":"x"}'],
    ['presence with bad users', '{"t":"presence","location":"T-1","users":[{"state":"x"}]}'],
    ['notify without kind', '{"t":"notify","sub":"s1"}'],
  ])('rejects %s', (_name, text) => {
    expect(parseServerFrame(text)).toBeNull();
  });

  it('marks malformed frames as malformed, not unknown', () => {
    expect(parseServerFrameResult('{"t":"reconnect"}')).toEqual({ ok: false, reason: 'malformed' });
    expect(parseServerFrameResult('nope')).toEqual({ ok: false, reason: 'malformed' });
  });

  it('treats an unknown op as updated', () => {
    const f = parseServerFrame(
      '{"t":"change","subs":["s1"],"ref":"T-1","event_type":"a.b.poked","op":"poked","version":1,"feed_seq":1}',
    );
    expect(f).toMatchObject({ op: 'updated' });
  });
});

describe('close codes', () => {
  it('are the ADR-0005 values', () => {
    expect(CLOSE_AUTH_ENDED).toBe(4401);
    expect(CLOSE_SLOW_CONSUMER).toBe(4008);
    expect(CLOSE_RESTART).toBe(1012);
  });
});
