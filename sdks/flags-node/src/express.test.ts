import { generatePolicyKey, signPolicy } from '@wrapt/analytics-conformance';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { hxFlagsExpress } from './express.ts';
import { rig, type Rig } from './test-helpers.ts';

const rigs: Rig[] = [];
afterEach(async () => {
  for (const r of rigs.splice(0)) await r.close();
});

async function flagsFor() {
  const r = await rig();
  rigs.push(r);
  const key = generatePolicyKey();
  const now = Math.floor(Date.now() / 1000);
  r.server.setPolicy(
    signPolicy(
      {
        version: 1,
        issued_at: now,
        expires_at: now + 3600,
        default_mode: 'full',
        modes: {},
        consent_cookie: '_hx_consent',
      },
      { kid: 'k1', privateKey: key.privateKey },
    ),
  );
  const flags = r.flags({ policyKeys: { k1: key.publicKey } });
  await flags.ready();
  return flags;
}

describe('hxFlagsExpress', () => {
  it('appends the cookies without dropping existing ones, stores the visitor, calls next', async () => {
    const flags = await flagsFor();
    const appended: [string, string][] = [];
    const res = {
      locals: {} as Record<string, unknown>,
      append: (n: string, v: string) => appended.push([n, v]),
    };
    const next = vi.fn();
    await hxFlagsExpress(flags)(
      { headers: {}, originalUrl: '/p?hx_force=AB-1%3AB', url: '/' },
      res,
      next,
    );
    expect(next).toHaveBeenCalledWith();
    const v = res.locals.hxFlags as { visitorId: string; enrolled: boolean };
    expect(v.enrolled).toBe(true);
    expect(appended.map(([n]) => n)).toEqual(['Set-Cookie', 'Set-Cookie']);
    expect(appended[0]?.[1]).toContain(`_hx_id=${v.visitorId}`);
    expect(appended[1]?.[1]).toContain('_hx_force=');
  });

  it('falls back to setHeader and keeps a Set-Cookie that is already there', async () => {
    const flags = await flagsFor();
    const headers = new Map<string, string | string[]>([['set-cookie', 'a=1']]);
    const res = {
      locals: {} as Record<string, unknown>,
      getHeader: (n: string) => headers.get(n.toLowerCase()),
      setHeader: (n: string, v: string | string[]) => headers.set(n.toLowerCase(), v),
    };
    const next = vi.fn();
    await hxFlagsExpress(flags)({ headers: {}, url: '/' }, res, next);
    const out = headers.get('set-cookie') as string[];
    expect(out[0]).toBe('a=1');
    expect(out[1]).toMatch(/^_hx_id=/);
    expect(next).toHaveBeenCalledWith();
  });

  it('passes an error to next(err)', async () => {
    const flags = await flagsFor();
    const boom = new Error('boom');
    const req = {
      get headers(): Record<string, string> {
        throw boom;
      },
      url: '/',
    };
    const next = vi.fn();
    await hxFlagsExpress(flags)(req, { locals: {}, append: vi.fn() }, next);
    expect(next).toHaveBeenCalledWith(boom);
  });

  it('takes attributes as an object or a function of the request', async () => {
    const flags = await flagsFor();
    for (const attributes of [{ plan: 'pro' }, () => ({ plan: 'pro' })]) {
      const res = { locals: {} as Record<string, unknown>, append: vi.fn() };
      await hxFlagsExpress(flags, { attributes })({ headers: {}, url: '/' }, res, vi.fn());
      const v = res.locals.hxFlags as { bootstrap(): { attributes: Record<string, unknown> } };
      expect(v.bootstrap().attributes.plan).toBe('pro');
    }
  });
});
