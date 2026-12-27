import {
  generatePolicyKey,
  loadPolicyVectors,
  signJws,
  signPolicy,
  startFakeFlagsServer,
  verifyPolicyJws,
  type FakeFlagsServer,
  type PolicyDocument,
} from '@wrapt/analytics-conformance';
import { afterEach, describe, expect, it } from 'vitest';
import { PolicyProvider, verifyPolicy } from './policy.ts';

describe('verifyPolicy against the shared vectors', () => {
  const { keys, cases } = loadPolicyVectors();
  it('has cases', () => {
    expect(cases.length).toBeGreaterThanOrEqual(8);
  });
  it.each(cases.map((c) => [c.name, c] as const))('%s', (_name, c) => {
    expect(verifyPolicy(c.jws, keys, c.now)).toEqual(c.expect);
    expect(verifyPolicy(c.jws, keys, c.now)).toEqual(verifyPolicyJws(c.jws, keys, c.now));
  });
});

describe('verifyPolicy edge cases', () => {
  const key = generatePolicyKey();
  const keys = { k1: key.publicKey };
  const doc: PolicyDocument = {
    version: 1,
    issued_at: 100,
    expires_at: 200,
    default_mode: 'full',
    modes: { DE: 'consent_required' },
    consent_cookie: '_hx_consent',
  };
  it('accepts a runtime-signed policy and rejects at expires_at', () => {
    const jws = signPolicy(doc, { kid: 'k1', privateKey: key.privateKey });
    expect(verifyPolicy(jws, keys, 199)).toEqual({ ok: true, policy: doc });
    expect(verifyPolicy(jws, keys, 200)).toEqual({ ok: false, reason: 'expired' });
  });
  it('rejects alg none and HS256 as alg, a prototype kid as kid, a non-JSON payload as format', () => {
    expect(verifyPolicy(signJws({ alg: 'none', kid: 'k1' }, '{}', undefined), keys, 1)).toEqual({
      ok: false,
      reason: 'alg',
    });
    expect(
      verifyPolicy(signJws({ alg: 'EdDSA', kid: '__proto__' }, '{}', key.privateKey), keys, 1),
    ).toEqual({ ok: false, reason: 'kid' });
    expect(
      verifyPolicy(signJws({ alg: 'EdDSA', kid: 'k1' }, 'not json', key.privateKey), keys, 1),
    ).toEqual({ ok: false, reason: 'format' });
    expect(verifyPolicy('a.b', keys, 1)).toEqual({ ok: false, reason: 'format' });
    expect(verifyPolicy('', keys, 1)).toEqual({ ok: false, reason: 'format' });
  });
  it('treats a malformed key in the keyring as a bad signature, not a crash', () => {
    const jws = signPolicy(doc, { kid: 'k1', privateKey: key.privateKey });
    expect(verifyPolicy(jws, { k1: 'AAAA' }, 1)).toEqual({ ok: false, reason: 'signature' });
  });
});

describe('PolicyProvider', () => {
  const servers: FakeFlagsServer[] = [];
  afterEach(async () => {
    for (const s of servers.splice(0)) await s.close();
  });
  async function setup(): Promise<{
    server: FakeFlagsServer;
    clock: { ms: number };
    key: ReturnType<typeof generatePolicyKey>;
    sign(over?: Partial<PolicyDocument>): string;
    provider(extra?: { keys?: Record<string, string> }): PolicyProvider;
    errors: string[];
  }> {
    const server = await startFakeFlagsServer();
    servers.push(server);
    const key = generatePolicyKey();
    const clock = { ms: 1_000_000_000_000 };
    const errors: string[] = [];
    const sign = (over: Partial<PolicyDocument> = {}): string =>
      signPolicy(
        {
          version: 1,
          issued_at: Math.floor(clock.ms / 1000),
          expires_at: Math.floor(clock.ms / 1000) + 24 * 3600,
          default_mode: 'full',
          modes: { DE: 'consent_required' },
          consent_cookie: '_hx_consent',
          ...over,
        },
        { kid: 'k1', privateKey: key.privateKey },
      );
    return {
      server,
      clock,
      key,
      sign,
      errors,
      provider: (extra) =>
        new PolicyProvider({
          url: `${server.url}/_hx/policy`,
          keys: extra?.keys ?? { k1: key.publicKey },
          fetchTimeoutMs: 1000,
          now: () => clock.ms,
          onError: (m) => errors.push(m),
        }),
    };
  }
  const policyRequests = (s: FakeFlagsServer): number =>
    s.requests.filter((r) => r.path === '/_hx/policy').length;

  it('fetches, verifies and caches for at most one hour', async () => {
    const t = await setup();
    t.server.setPolicy(t.sign());
    const p = t.provider();
    expect((await p.get())?.default_mode).toBe('full');
    await p.get();
    expect(policyRequests(t.server)).toBe(1);
    t.clock.ms += 59 * 60_000;
    await p.get();
    expect(policyRequests(t.server)).toBe(1);
    t.clock.ms += 2 * 60_000;
    t.server.setPolicy(t.sign({ version: 2, default_mode: 'consent_required' }));
    expect((await p.get())?.version).toBe(2);
    expect(policyRequests(t.server)).toBe(2);
  });

  it('never serves a policy past expires_at', async () => {
    const t = await setup();
    const now = Math.floor(t.clock.ms / 1000);
    t.server.setPolicy(t.sign({ expires_at: now + 60 }));
    const p = t.provider();
    expect(await p.get()).toBeDefined();
    t.clock.ms += 61_000;
    t.server.setPolicy(undefined);
    expect(await p.get()).toBeUndefined();
    expect(t.errors.length).toBeGreaterThan(0);
  });

  it('refreshes once for concurrent callers (single flight)', async () => {
    const t = await setup();
    t.server.script('/_hx/policy', [
      {
        status: 200,
        body: t.sign(),
        delayMs: 100,
        headers: { 'Content-Type': 'application/jose' },
      },
    ]);
    const p = t.provider();
    const got = await Promise.all([p.get(), p.get(), p.get(), p.get()]);
    expect(got.every((g) => g?.version === 1)).toBe(true);
    expect(policyRequests(t.server)).toBe(1);
  });

  it('keeps a still-valid policy when a refresh fails', async () => {
    const t = await setup();
    t.server.setPolicy(t.sign());
    const p = t.provider();
    await p.get();
    t.clock.ms += 2 * 3600_000;
    t.server.setPolicy('garbage');
    expect((await p.get())?.version).toBe(1);
    expect(t.errors).toHaveLength(1);
  });

  it('fails closed (undefined) with no valid policy, and backs off between failed attempts', async () => {
    const t = await setup();
    const p = t.provider();
    expect(await p.get()).toBeUndefined(); // 404
    expect(await p.get()).toBeUndefined();
    expect(policyRequests(t.server)).toBe(1);
    expect(t.errors).toHaveLength(1);
    t.clock.ms += 10_000;
    t.server.setPolicy(t.sign());
    expect((await p.get())?.version).toBe(1);
  });

  it('rejects a policy signed by a key that is not in the keyring', async () => {
    const t = await setup();
    t.server.setPolicy(t.sign());
    const p = t.provider({ keys: {} });
    expect(await p.get()).toBeUndefined();
    expect(t.errors[0]).toMatch(/kid/);
  });

  it('fails closed without a URL', async () => {
    const errors: string[] = [];
    const p = new PolicyProvider({ keys: {}, now: () => 0, onError: (m) => errors.push(m) });
    expect(await p.get()).toBeUndefined();
    expect(errors).toHaveLength(1);
  });
});
