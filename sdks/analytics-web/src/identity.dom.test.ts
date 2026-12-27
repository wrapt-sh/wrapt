import { webcrypto } from 'node:crypto';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { Message } from '@wrapt/analytics-core';
import { makeToken } from './linker.ts';
import { makeRig, type Rig } from './testing.ts';

const A = '0190a3b4-5c6d-7e8f-9a0b-1c2d3e4f5a6b';
const B = '0190a3b4-5c6d-7e8f-9a0b-aaaaaaaaaaaa';
const full = { mode: 'full', version: 1 } as const;
const subtle = webcrypto.subtle as unknown as SubtleCrypto;
let rig: Rig;

beforeEach(() => {
  vi.useFakeTimers({
    toFake: ['setTimeout', 'clearTimeout', 'setInterval', 'clearInterval', 'Date'],
  });
  vi.setSystemTime(new Date('2026-10-26T10:00:00Z'));
});
afterEach(() => {
  rig.dispose();
  vi.useRealTimers();
});

/** WebCrypto resolves on the real event loop; poll it with the real setImmediate. */
async function until(cond: () => boolean): Promise<void> {
  for (let i = 0; i < 200 && !cond(); i++) await new Promise((r) => setImmediate(r));
}

const byName = (r: Rig, name: string): Message[] => r.messages().filter((m) => m.event === name);

describe('identify, group and reset', () => {
  it('identify sets userId on later messages', async () => {
    rig = makeRig({ policy: full, cookies: { _hx_id: A } });
    rig.hx.identify('u1', { email: 'jane@acme.example' });
    rig.hx.track('t');
    await rig.hx.flush();
    const [page, ident, t] = rig.messages() as [Message, Message, Message];
    expect(page.userId).toBeUndefined();
    expect(ident).toMatchObject({
      type: 'identify',
      userId: 'u1',
      anonymousId: A,
      traits: { email: 'jane@acme.example' },
    });
    expect(t.userId).toBe('u1');
  });

  it('group sends a group message and later messages carry groupId and groups', async () => {
    rig = makeRig({ policy: full, cookies: { _hx_id: A } });
    rig.hx.group('account', 'acme', { plan: 'team' });
    rig.hx.group('workspace', 'ws-1');
    rig.hx.track('t');
    await rig.hx.flush();
    const msgs = rig.messages();
    const g = msgs.find((m) => m.type === 'group') as Message;
    expect(g.groupId).toBe('acme');
    expect(g.traits).toEqual({ plan: 'team' });
    const t = msgs.at(-1) as Message;
    expect(t.context.groupId).toBe('acme');
    expect(t.context.groups).toEqual({ account: 'acme', workspace: 'ws-1' });
  });

  it('reset flushes first, expires the id cookies and forgets user and groups', async () => {
    rig = makeRig({ policy: full, cookies: { _hx_id: A, _hx_sid: 's' } });
    rig.hx.identify('u1');
    rig.hx.group('account', 'acme');
    rig.hx.track('before');
    rig.hx.reset();
    expect(rig.sent).toHaveLength(1); // flushed synchronously, before anything changed
    expect(rig.sent[0]?.body.batch.at(-1)).toMatchObject({
      event: 'before',
      anonymousId: A,
      userId: 'u1',
    });
    expect(document.cookie).not.toContain('_hx_id');
    expect(document.cookie).not.toContain('_hx_sid');
    rig.hx.track('after');
    await rig.hx.flush();
    const after = byName(rig, 'after')[0] as Message;
    expect(after.anonymousId).toBeUndefined();
    expect(after.userId).toBeUndefined();
    expect(after.context.groupId).toBeUndefined();
  });
});

describe('identity snapshot (D5)', () => {
  it('a failed batch is retried byte-identical after reset() and identify(U2)', async () => {
    rig = makeRig({ policy: full, cookies: { _hx_id: A }, env: { random: () => 0 } });
    rig.respond.next = [503, 503];
    rig.hx.identify('U1');
    rig.hx.track('t1');
    await rig.hx.flush(); // 503
    const first = rig.sent[0]?.body.batch.map((m) => JSON.stringify(m)) as string[];
    expect(first.length).toBeGreaterThan(0);
    rig.hx.reset(); // flushes again (503), then new epoch
    document.cookie = `_hx_id=${B}; Path=/`; // the edge issues a new id
    rig.hx.identify('U2');
    rig.hx.track('t2');
    await vi.advanceTimersByTimeAsync(60_000);
    await rig.hx.flush();
    const sent = rig.sent.flatMap((s) => s.body.batch);
    const t1 = sent.filter((m) => m.event === 't1');
    expect(t1.length).toBeGreaterThanOrEqual(3);
    for (const m of t1) {
      expect(m.anonymousId).toBe(A);
      expect(m.userId).toBe('U1');
    }
    // every transmission of an early message is byte-identical
    for (const raw of first) {
      const id = (JSON.parse(raw) as Message).messageId;
      const copies = sent.filter((m) => m.messageId === id).map((m) => JSON.stringify(m));
      expect(new Set(copies)).toEqual(new Set([raw]));
    }
    const t2 = byName(rig, 't2')[0] as Message;
    expect(t2.anonymousId).toBe(B);
    expect(t2.userId).toBe('U2');
  });

  it('a message built without an id takes the cookie that appeared in the same epoch', async () => {
    rig = makeRig({ policy: full });
    rig.hx.track('first');
    document.cookie = `_hx_id=${A}; Path=/`; // the edge answered an earlier request
    await rig.hx.flush();
    for (const m of rig.messages()) expect(m.anonymousId).toBe(A);
  });

  it('is serialised once: an id that appears after the first attempt is not added to a retry', async () => {
    rig = makeRig({ policy: full, env: { random: () => 0 } });
    rig.respond.next = [503];
    rig.hx.track('x');
    await rig.hx.flush();
    expect(rig.sent[0]?.body.batch.every((m) => m.anonymousId === undefined)).toBe(true);
    document.cookie = `_hx_id=${A}; Path=/`;
    await vi.advanceTimersByTimeAsync(5000);
    expect(rig.sent).toHaveLength(2);
    expect(rig.sent[1]?.body.batch.every((m) => m.anonymousId === undefined)).toBe(true);
    rig.hx.track('later');
    await rig.hx.flush();
    expect(byName(rig, 'later')[0]?.anonymousId).toBe(A);
  });
});

describe('linker adoption', () => {
  const adopt = async (search: string, o: Parameters<typeof makeRig>[0] = {}): Promise<Rig> => {
    const r = makeRig({ policy: full, url: `/${search}`, ...o });
    await r.hx.flush();
    return r;
  };

  it('adopts a fresh valid token, strips the parameter and sends one pageview', async () => {
    const token = await makeToken(subtle, A, Date.now());
    rig = await adopt(`?a=1&_hxl=${token}`);
    expect(window.location.search).toBe('?a=1');
    expect(rig.messages().filter((m) => m.type === 'page')).toHaveLength(1);
    expect(rig.messages()[0]?.anonymousId).toBe(A);
    expect(rig.messages()[0]?.context.page?.search).toBe('?a=1');
  });

  it('rejects a bad signature, an expired token, an existing cookie and a gated tracker, but still strips', async () => {
    const good = await makeToken(subtle, A, Date.now());
    const bad = `${good.slice(0, -1)}${good.endsWith('0') ? '1' : '0'}`;
    rig = await adopt(`?_hxl=${bad}`);
    expect(rig.messages()[0]?.anonymousId).toBeUndefined();
    expect(window.location.search).toBe('');
    rig.dispose();

    const old = await makeToken(subtle, A, Date.now() - 121_000);
    rig = await adopt(`?_hxl=${old}`);
    expect(rig.messages()[0]?.anonymousId).toBeUndefined();
    rig.dispose();

    rig = await adopt(`?_hxl=${good}`, { cookies: { _hx_id: B } });
    expect(rig.messages()[0]?.anonymousId).toBe(B);
    rig.dispose();

    rig = await adopt(`?_hxl=${good}`, { policy: { mode: 'consent_required', version: 1 } });
    expect(rig.sent).toHaveLength(0);
    expect(window.location.search).toBe('');
    rig.hx.consent({ analytics: true });
    await rig.hx.flush();
    expect(rig.messages().every((m) => m.anonymousId === undefined)).toBe(true);
  });
});

describe('linker adoption and cookie expiry (PR 88 M4)', () => {
  it('retires the adopted ID once the edge has set _hx_id, so an expired cookie does not revive it', async () => {
    const token = await makeToken(subtle, A, Date.now());
    rig = makeRig({ policy: full, url: `/?_hxl=${token}` });
    await rig.hx.flush();
    expect(rig.messages()[0]?.anonymousId).toBe(A);
    document.cookie = `_hx_id=${B}; Path=/`; // the edge established the identity
    rig.hx.track('with_cookie');
    document.cookie = '_hx_id=; Max-Age=0; Path=/'; // ITP expires it
    rig.hx.track('after_expiry');
    await rig.hx.flush();
    const withCookie = byName(rig, 'with_cookie')[0];
    const after = byName(rig, 'after_expiry')[0];
    expect(withCookie?.anonymousId).toBe(B);
    expect(after?.anonymousId).toBeUndefined();
  });
});

describe('linker decoration', () => {
  const link = (href: string): HTMLAnchorElement => {
    const a = document.createElement('a');
    a.href = href;
    document.body.appendChild(a);
    return a;
  };
  const press = (a: Element, type = 'pointerdown'): void => {
    a.dispatchEvent(new Event(type, { bubbles: true }));
  };
  afterEach(() => {
    document.body.innerHTML = '';
  });

  it('decorates only configured hosts, with a verifiable token refreshed every 60 s', async () => {
    rig = makeRig({
      policy: full,
      cookies: { _hx_id: A },
      init: { crossDomain: ['shop.example'] },
    });
    const shop = link('https://shop.example/cart?x=1');
    const other = link('https://other.example/');
    await until(() => {
      press(shop);
      return shop.href.includes('_hxl');
    });
    press(other);
    expect(other.href).toBe('https://other.example/');
    const u = new URL(shop.href);
    expect(u.searchParams.get('x')).toBe('1');
    const t1 = u.searchParams.get('_hxl') as string;
    const [id, ts, sig] = t1.split('.') as [string, string, string];
    expect(id).toBe(A);
    expect(Number(ts)).toBe(Math.floor(Date.now() / 1000));
    expect(sig).toMatch(/^[0-9a-f]{16}$/);

    await vi.advanceTimersByTimeAsync(60_000);
    const shop2 = link('https://shop.example/pricing');
    await until(() => {
      press(shop2, 'keydown');
      return (
        shop2.href.includes('_hxl') &&
        Number(new URL(shop2.href).searchParams.get('_hxl')?.split('.')[1]) > Number(ts)
      );
    });
    const t2 = new URL(shop2.href).searchParams.get('_hxl') as string;
    expect(Number(t2.split('.')[1])).toBe(Number(ts) + 60);
  });

  it('does nothing without an id', async () => {
    rig = makeRig({ policy: full, init: { crossDomain: ['shop.example'] } });
    const shop = link('https://shop.example/');
    press(shop);
    await until(() => false);
    press(shop);
    expect(shop.href).toBe('https://shop.example/');
  });
});

describe('signup hidden field', () => {
  const form = (): HTMLInputElement => {
    document.body.innerHTML = '<form id="f"><input name="hx_anonymous_id" value=""></form>';
    return document.querySelector('input') as HTMLInputElement;
  };
  const submit = (): void => {
    document
      .querySelector('form')
      ?.dispatchEvent(new Event('submit', { bubbles: true, cancelable: true }));
  };
  afterEach(() => {
    document.body.innerHTML = '';
  });

  it('is filled on submit when an id exists', () => {
    rig = makeRig({ policy: full, cookies: { _hx_id: A } });
    const input = form();
    submit();
    expect(input.value).toBe(A);
  });

  it('stays empty without an id or without device use', () => {
    rig = makeRig({ policy: { mode: 'consent_required', version: 1 }, cookies: { _hx_id: A } });
    const input = form();
    submit();
    expect(input.value).toBe('');
  });
});
