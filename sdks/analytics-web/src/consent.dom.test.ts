import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { decodeConsentCookie, type CollectionMode, type Message } from '@wrapt/analytics-core';
import { makeRig, type Rig } from './testing.ts';

const ID = '0190a3b4-5c6d-7e8f-9a0b-1c2d3e4f5a6b';
let rig: Rig;

beforeEach(() => {
  vi.useFakeTimers();
  vi.setSystemTime(new Date('2026-10-26T10:00:00Z'));
});
afterEach(() => {
  rig.dispose();
  vi.useRealTimers();
  vi.restoreAllMocks();
});

const evidence = (r: Rig): Message[] => r.messages().filter((m) => m.event === '$consent');
const others = (r: Rig): Message[] => r.messages().filter((m) => m.event !== '$consent');
const consentOf = (m: Message): Record<string, unknown> =>
  m.context.consent as Record<string, unknown>;
const props = (m: Message): Record<string, Record<string, unknown>> =>
  m.properties as Record<string, Record<string, unknown>>;

describe('consent_required', () => {
  it('sends nothing, reads no ID cookie and uses no storage until analytics is granted', async () => {
    const setItem = vi.spyOn(Storage.prototype, 'setItem');
    rig = makeRig({ policy: { mode: 'consent_required', version: 3 }, cookies: { _hx_id: ID } });
    const readsAfterInit = rig.cookieReads();
    rig.hx.track('before_consent');
    rig.hx.identify('u1');
    await vi.advanceTimersByTimeAsync(10_000);
    await rig.hx.flush();
    expect(rig.sent).toHaveLength(0);
    expect(setItem).not.toHaveBeenCalled();
    expect(rig.cookieReads()).toBe(readsAfterInit);
  });

  it('on grant sends the held messages stamped granted with the identity rule, after the $consent record', async () => {
    rig = makeRig({
      policy: { mode: 'consent_required', version: 3 },
      url: '/pricing?utm_source=news',
    });
    rig.hx.track('before_consent', { n: 1 });
    document.cookie = `_hx_id=${ID}; Path=/`; // the edge issued it after consent elsewhere
    rig.hx.consent({ analytics: true, ad_storage: false });
    await rig.hx.flush();
    const msgs = rig.messages();
    expect(msgs.map((m) => m.event ?? m.type)).toEqual(['$consent', 'page', 'before_consent']);
    const [ev, page, track] = msgs as [Message, Message, Message];
    expect(ev.anonymousId).toBeUndefined(); // undecided before: no device use
    expect(ev.context.harness?.evidence).toBe(true);
    expect(props(ev).previous?.analytics).toBe('unknown');
    expect(props(ev).current?.analytics).toBe('granted');
    expect(ev.properties).toMatchObject({
      mode: 'consent_required',
      policy_version: 3,
      source: 'api',
    });
    for (const m of [page, track]) {
      expect(m.anonymousId).toBe(ID);
      expect(consentOf(m)).toMatchObject({
        analytics: 'granted',
        ad_storage: 'denied',
        ad_user_data: 'unknown',
      });
      expect(m.context.campaign).toEqual({ source: 'news' });
    }
    const mirror = decodeConsentCookie(
      decodeURIComponent(/_hx_consent=([^;]+)/.exec(document.cookie)?.[1] ?? ''),
    );
    expect(mirror).toEqual({ choice: { analytics: true, ad_storage: false }, version: 3 });
  });

  it('first-time denial sends exactly one ID-less $consent and nothing else', async () => {
    rig = makeRig({ policy: { mode: 'consent_required', version: 3 }, cookies: { _hx_id: ID } });
    rig.hx.track('held');
    rig.hx.consent({ analytics: false, ad_storage: false });
    rig.hx.track('after');
    await vi.advanceTimersByTimeAsync(5000);
    await rig.hx.flush();
    expect(rig.messages()).toHaveLength(1);
    const [ev] = rig.messages() as [Message];
    expect(ev.event).toBe('$consent');
    expect(ev.anonymousId).toBeUndefined();
    expect(ev.userId).toBeUndefined();
    expect(props(ev).current?.analytics).toBe('denied');
    expect(ev.context.harness?.evidence).toBe(true);
  });

  it('fails closed when no policy is given', async () => {
    rig = makeRig({ policy: 'none' });
    rig.hx.track('x');
    await rig.hx.flush();
    expect(rig.sent).toHaveLength(0);
    rig.hx.consent({ analytics: true });
    await rig.hx.flush();
    expect(evidence(rig)[0]?.properties).toMatchObject({ mode: 'consent_required' });
  });

  it('bounds the held buffer to the newest 100 messages', async () => {
    rig = makeRig({ policy: { mode: 'consent_required', version: 1 } });
    for (let i = 0; i < 150; i++) rig.hx.track(`e_${i}`);
    rig.hx.consent({ analytics: true });
    await rig.hx.flush();
    const names = others(rig).map((m) => m.event);
    expect(names).toHaveLength(100);
    expect(names.at(-1)).toBe('e_149');
    expect(names[0]).toBe('e_50');
  });
});

describe('exempt_measurement', () => {
  it('counts cookieless before a decision and stops after denial', async () => {
    const setItem = vi.spyOn(Storage.prototype, 'setItem');
    rig = makeRig({ policy: { mode: 'exempt_measurement', version: 2 }, cookies: { _hx_id: ID } });
    rig.hx.identify('u1', { email: 'jane@acme.example' });
    rig.hx.track('seen');
    await rig.hx.flush();
    const first = rig.messages();
    expect(first.map((m) => m.event ?? m.type)).toEqual(['page', 'seen']);
    for (const m of first) {
      expect(m.anonymousId).toBeUndefined();
      expect(m.userId).toBeUndefined();
      expect(consentOf(m).analytics).toBe('exempt');
    }
    expect(setItem).not.toHaveBeenCalled();
    rig.hx.consent({ analytics: false });
    rig.hx.track('after');
    await vi.advanceTimersByTimeAsync(5000);
    await rig.hx.flush();
    const later = rig.messages().slice(first.length);
    expect(later.map((m) => m.event)).toEqual(['$consent']);
    expect(props(later[0] as Message).previous?.analytics).toBe('exempt');
  });
});

describe('full', () => {
  it('sends not_required with the anonymous id from _hx_id', async () => {
    rig = makeRig({ policy: { mode: 'full', version: 1 }, cookies: { _hx_id: ID } });
    await rig.hx.flush();
    const [page] = rig.messages() as [Message];
    expect(page.anonymousId).toBe(ID);
    expect(consentOf(page).analytics).toBe('not_required');
  });
});

describe('consent evidence in every mode (D7a)', () => {
  const modes: [CollectionMode, boolean, boolean][] = [
    // mode, grant record carries the id, withdrawal record carries the id
    ['consent_required', false, true],
    ['exempt_measurement', false, true],
    ['full', true, true],
  ];
  for (const [mode, grantId, withdrawId] of modes) {
    it(`${mode}: undecided -> grant -> withdrawal`, async () => {
      rig = makeRig({ policy: { mode, version: 4 }, cookies: { _hx_id: ID } });
      rig.hx.consent({ analytics: true });
      await rig.hx.flush();
      rig.hx.track('while_granted');
      rig.hx.consent({ analytics: false });
      rig.hx.track('after_withdrawal');
      await vi.advanceTimersByTimeAsync(5000);
      await rig.hx.flush();
      const ev = evidence(rig);
      expect(ev).toHaveLength(2);
      const [grant, withdraw] = ev as [Message, Message];
      expect(props(grant).current?.analytics).toBe('granted');
      expect(props(withdraw).previous?.analytics).toBe('granted');
      expect(props(withdraw).current?.analytics).toBe('denied');
      expect(grant.anonymousId).toBe(grantId ? ID : undefined);
      expect(withdraw.anonymousId).toBe(withdrawId ? ID : undefined);
      expect(grant.context.harness?.evidence).toBe(true);
      expect(withdraw.context.harness?.evidence).toBe(true);
      // `while_granted` was pending when the visitor withdrew; nothing but evidence follows
      const all = rig.messages();
      const at = all.indexOf(withdraw);
      expect(all.slice(at + 1).filter((m) => m.event !== '$consent')).toEqual([]);
      expect(all.map((m) => m.event)).not.toContain('after_withdrawal');
    });
  }

  it('queues the withdrawal record before cookies are deleted', async () => {
    rig = makeRig({ policy: { mode: 'full', version: 1 }, cookies: { _hx_id: ID } });
    await rig.hx.flush();
    const writesBefore = rig.cookieWrites.length;
    rig.hx.consent({ analytics: false });
    const deletes = rig.cookieWrites.slice(writesBefore).filter((w) => w.startsWith('_hx_id='));
    expect(deletes.length).toBeGreaterThan(0);
    await rig.hx.flush();
    const rec = evidence(rig).at(-1) as Message;
    expect(rec.anonymousId).toBe(ID);
    expect(document.cookie).not.toContain('_hx_id=');
  });
});

describe('withdrawal cleans the device', () => {
  it('expires _hx_id and _hx_sid, drops the _hx_q store, and writes the denial to the mirror', () => {
    rig = makeRig({
      policy: { mode: 'full', version: 5 },
      cookies: { _hx_id: ID, _hx_sid: 'sess-1' },
    });
    localStorage.setItem('_hx_q', '[]');
    rig.hx.consent({ analytics: false });
    const expired = (name: string): boolean =>
      rig.cookieWrites.some(
        (w) => w.startsWith(`${name}=;`) && w.includes('Max-Age=0') && w.includes('Path=/'),
      );
    expect(expired('_hx_id')).toBe(true);
    expect(expired('_hx_sid')).toBe(true);
    expect(localStorage.getItem('_hx_q')).toBeNull();
    const raw = rig.cookieWrites.find((w) => w.startsWith('_hx_consent='));
    expect(raw).toContain('SameSite=Lax');
    expect(raw).toContain('Path=/');
    expect(raw).toContain(`Max-Age=${13 * 30 * 24 * 60 * 60}`);
    expect(decodeURIComponent(raw?.split(';')[0]?.split('=')[1] ?? '')).toBe('a=0;v=5');
  });

  it('never writes _hx_id with a value', async () => {
    rig = makeRig({ policy: { mode: 'full', version: 1 }, cookies: { _hx_id: ID } });
    rig.hx.identify('u1');
    rig.hx.consent({ analytics: true });
    rig.hx.reset();
    rig.hx.consent({ analytics: false });
    await rig.hx.flush();
    const idWrites = rig.cookieWrites.filter((w) => w.startsWith('_hx_id='));
    expect(idWrites.length).toBeGreaterThan(0);
    for (const w of idWrites) expect(w).toMatch(/^_hx_id=; Max-Age=0/);
  });
});

describe('mirror, GPC and merge', () => {
  it('restores a granted choice from _hx_consent on load', async () => {
    rig = makeRig({
      policy: { mode: 'consent_required', version: 1 },
      cookies: { _hx_consent: encodeURIComponent('a=1;as=0;aud=0;ap=0;v=1'), _hx_id: ID },
    });
    await rig.hx.flush();
    const [page] = rig.messages() as [Message];
    expect(page.type).toBe('page');
    expect(page.anonymousId).toBe(ID);
    expect(consentOf(page)).toEqual({
      analytics: 'granted',
      ad_storage: 'denied',
      ad_user_data: 'denied',
      ad_personalization: 'denied',
    });
    expect(evidence(rig)).toHaveLength(0);
  });

  it('a stored denial sends nothing and expires the id cookies on load', async () => {
    rig = makeRig({
      policy: { mode: 'full', version: 1 },
      cookies: { _hx_consent: encodeURIComponent('a=0;v=1'), _hx_id: ID },
    });
    rig.hx.track('x');
    await rig.hx.flush();
    expect(rig.sent).toHaveLength(0);
    expect(rig.cookieWrites.some((w) => w.startsWith('_hx_id=;'))).toBe(true);
  });

  it('GPC forces the ad signals to denied', async () => {
    rig = makeRig({ policy: { mode: 'full', version: 1 }, gpc: true });
    rig.hx.consent({ ad_storage: true, ad_user_data: true });
    rig.hx.track('x');
    await rig.hx.flush();
    for (const m of rig.messages()) {
      expect(consentOf(m)).toMatchObject({
        ad_storage: 'denied',
        ad_user_data: 'denied',
        ad_personalization: 'denied',
      });
    }
  });

  it('merges partial choices and records source and cmp version', async () => {
    rig = makeRig({ policy: { mode: 'full', version: 1 } });
    rig.hx.consent({ analytics: true });
    rig.hx.consent({ ad_user_data: true }, { source: 'cmp', cmpVersion: 'cmp-9' });
    await rig.hx.flush();
    const ev = evidence(rig);
    expect(ev).toHaveLength(2);
    expect(ev[1]?.properties).toMatchObject({ source: 'cmp', cmp_version: 'cmp-9' });
    expect(props(ev[1] as Message).current).toMatchObject({
      analytics: 'granted',
      ad_user_data: 'granted',
    });
    rig.hx.consent({ ad_user_data: true }); // no change: no record
    await rig.hx.flush();
    expect(evidence(rig)).toHaveLength(2);
  });
});

describe('review fixes (PR 88)', () => {
  it('B1: withdrawal sends only the $consent record, never the pending ordinary messages', async () => {
    rig = makeRig({ policy: { mode: 'full', version: 1 }, cookies: { _hx_id: ID } });
    for (let i = 0; i < 8; i += 1) rig.hx.track(`pending_${i}`); // 8 + the init page = 9 pending
    expect(rig.sent).toHaveLength(0);
    rig.hx.consent({ analytics: false });
    await rig.hx.flush();
    await vi.advanceTimersByTimeAsync(10_000);
    expect(rig.messages().map((m) => m.event ?? m.type)).toEqual(['$consent']);
  });

  it('B2: exempt measurement carries no userId, groupId or groups; groups set after a grant do', async () => {
    rig = makeRig({ policy: { mode: 'exempt_measurement', version: 2 }, cookies: { _hx_id: ID } });
    rig.hx.identify('user-1');
    rig.hx.group('account', 'account-example');
    rig.hx.track('seen');
    await rig.hx.flush();
    for (const m of rig.messages()) {
      expect(m.userId).toBeUndefined();
      expect(m.groupId).toBeUndefined();
      expect(m.context.groupId).toBeUndefined();
      expect(m.context.groups).toBeUndefined();
    }
    expect(rig.messages().map((m) => m.event ?? m.type)).toEqual(['page', 'seen']);
    rig.hx.consent({ analytics: true });
    rig.hx.track('after_grant');
    await rig.hx.flush();
    const before = rig.messages().find((m) => m.event === 'after_grant') as Message;
    expect(before.context.groups).toBeUndefined(); // the dropped group call was not remembered
    expect(before.userId).toBeUndefined();
    rig.hx.group('account', 'account-two');
    rig.hx.track('later');
    await rig.hx.flush();
    const later = rig.messages().find((m) => m.event === 'later') as Message;
    expect(later.context.groupId).toBe('account-two');
    expect(later.context.groups).toEqual({ account: 'account-two' });
  });

  it('M1: reset() drops pre-consent held messages so they never join the next identity', async () => {
    rig = makeRig({ policy: { mode: 'consent_required', version: 3 } });
    rig.hx.identify('user-1');
    rig.hx.track('a');
    rig.hx.reset();
    rig.hx.identify('user-2');
    document.cookie = `_hx_id=${ID}; Path=/`;
    rig.hx.consent({ analytics: true });
    await rig.hx.flush();
    const msgs = rig.messages();
    expect(msgs.some((m) => m.event === 'a')).toBe(false);
    expect(msgs.some((m) => m.userId === 'user-1')).toBe(false);
    expect(JSON.stringify(msgs)).not.toContain('user-1');
  });
  it('M5: an ad-only mirror cookie keeps holding events in consent_required', async () => {
    rig = makeRig({
      policy: { mode: 'consent_required', version: 1 },
      cookies: { _hx_consent: encodeURIComponent('aud=1;v=1') },
    });
    rig.hx.track('x');
    await rig.hx.flush();
    expect(rig.sent).toHaveLength(0);
    document.cookie = `_hx_id=${ID}; Path=/`;
    rig.hx.consent({ analytics: true });
    await rig.hx.flush();
    const [page] = others(rig) as [Message];
    expect(consentOf(page)).toMatchObject({ analytics: 'granted', ad_user_data: 'granted' });
  });

  it('M5: an ad-only mirror cookie restores the ad signals in full mode', async () => {
    rig = makeRig({
      policy: { mode: 'full', version: 1 },
      cookies: { _hx_consent: encodeURIComponent('aud=1;ap=0;v=1'), _hx_id: ID },
    });
    await rig.hx.flush();
    const [page] = rig.messages() as [Message];
    expect(consentOf(page)).toMatchObject({
      analytics: 'not_required',
      ad_user_data: 'granted',
      ad_personalization: 'denied',
    });
  });
});
