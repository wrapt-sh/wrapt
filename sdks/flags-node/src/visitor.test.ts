import { runInNewContext } from 'node:vm';
import {
  generatePolicyKey,
  loadPolicyModes,
  signPolicy,
  type PolicyDocument,
} from '@wrapt/analytics-conformance';
import { encodeConsentCookie, uuidv7 } from '@wrapt/analytics-core';
import { afterEach, describe, expect, it } from 'vitest';
import type { Flags, FlagsOptions } from './flags.ts';
import { CLIENT_KEY, payload, rig, rule, type Rig } from './test-helpers.ts';

const V7 = /^[0-9a-f]{8}-[0-9a-f]{4}-7[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/;
const LS = String.fromCharCode(0x2028);
const PS = String.fromCharCode(0x2029);
const rigs: Rig[] = [];
afterEach(async () => {
  for (const r of rigs.splice(0)) await r.close();
});

interface Setup {
  r: Rig;
  flags: Flags;
  policy(over?: Partial<PolicyDocument>): void;
}

async function setup(
  opts: {
    publish?: boolean;
    policy?: boolean | Partial<PolicyDocument>;
    flags?: Partial<FlagsOptions>;
  } = {},
): Promise<Setup> {
  const r = await rig({ publish: opts.publish ?? true });
  rigs.push(r);
  const key = generatePolicyKey();
  const policy = (over: Partial<PolicyDocument> = {}): void => {
    const now = Math.floor(Date.now() / 1000);
    r.server.setPolicy(
      signPolicy(
        {
          version: 1,
          issued_at: now,
          expires_at: now + 86_400,
          default_mode: 'full',
          modes: { DE: 'consent_required', FR: 'exempt_measurement', US: 'full' },
          consent_cookie: '_hx_consent',
          ...over,
        },
        { kid: 'k1', privateKey: key.privateKey },
      ),
    );
  };
  if (opts.policy !== false) policy(typeof opts.policy === 'object' ? opts.policy : {});
  const flags = r.flags({ policyKeys: { k1: key.publicKey }, ...opts.flags });
  await flags.ready();
  return { r, flags, policy };
}

/** A request from a country in full mode, unless `headers` names another one. */
const req = (headers: Record<string, string> = {}, url = '/pricing') => ({
  headers: { 'cloudfront-viewer-country': 'US', ...headers },
  url,
});
const DE = { 'cloudfront-viewer-country': 'DE' };
const consent = (analytics: boolean): string =>
  `_hx_consent=${encodeURIComponent(encodeConsentCookie({ analytics }, 1))}`;

function idIn(flags: Flags, variant: 'A' | 'B'): string {
  for (let i = 0; i < 500; i++) {
    const id = uuidv7();
    if (flags.evaluator({ anonymousId: id, tracking: false }).getVariant('AB-1') === variant)
      return id;
  }
  throw new Error('no id');
}

describe('visitor: the issuer rule (ADR-0068)', () => {
  it('full mode and no cookie: issues a new UUIDv7 and enrols', async () => {
    const { flags } = await setup();
    const v = await flags.visitor(req({ 'cloudfront-viewer-country': 'US' }));
    expect(v.mode).toBe('full');
    expect(v.enrolled).toBe(true);
    expect(v.visitorId).toMatch(V7);
    expect(v.setCookie).toEqual([
      `_hx_id=${v.visitorId}; Path=/; Max-Age=33696000; SameSite=Lax; Secure`,
    ]);
  });

  it('adds Domain when configured and drops Secure only when secureCookies is false', async () => {
    const a = await setup({ flags: { cookieDomain: 'example.test' } });
    const va = await a.flags.visitor(req());
    expect(va.setCookie[0]).toBe(
      `_hx_id=${va.visitorId}; Path=/; Max-Age=33696000; SameSite=Lax; Secure; Domain=example.test`,
    );
    const b = await setup({ flags: { secureCookies: false } });
    const vb = await b.flags.visitor(req());
    expect(vb.setCookie[0]).toBe(`_hx_id=${vb.visitorId}; Path=/; Max-Age=33696000; SameSite=Lax`);
  });

  it('consent_required without a=1: no cookie, not enrolled, control, zero exposures', async () => {
    const { r, flags } = await setup();
    const stale = uuidv7();
    for (const headers of [DE, { ...DE, cookie: `_hx_id=${stale}` }]) {
      const v = await flags.visitor(req(headers));
      expect(v.mode).toBe('consent_required');
      expect(v.enrolled).toBe(false);
      expect(v.visitorId).toBeUndefined();
      expect(v.setCookie).toEqual([]);
      expect(v.evaluator.getVariant('AB-1')).toBeUndefined();
      expect(v.evaluator.isOn('new-checkout')).toBe(false);
      expect(v.evaluator.getValue('new-checkout', 'dflt')).toBe(false);
      v.evaluator.track('AB-1');
      expect(v.bootstrap().attributes).not.toHaveProperty('visitor_id');
    }
    await r.analytics.flush({ timeout: 1000 });
    expect(r.delivered()).toHaveLength(0);
    expect(flags.stats().exposures).toBe(0);
  });

  it('consent_required with a=1: issues the id', async () => {
    const { flags } = await setup();
    const v = await flags.visitor(req({ ...DE, cookie: consent(true) }));
    expect(v.enrolled).toBe(true);
    expect(v.setCookie[0]).toMatch(/^_hx_id=/);
  });

  it('exempt_measurement is not an issuer mode either', async () => {
    const { flags } = await setup();
    const v = await flags.visitor(req({ 'cloudfront-viewer-country': 'FR' }));
    expect(v.mode).toBe('exempt_measurement');
    expect(v.enrolled).toBe(false);
  });

  it('a=0 in full mode: not enrolled, no cookie', async () => {
    const { flags } = await setup();
    const v = await flags.visitor(
      req({ 'cloudfront-viewer-country': 'US', cookie: consent(false) }),
    );
    expect(v.mode).toBe('full');
    expect(v.enrolled).toBe(false);
    expect(v.setCookie).toEqual([]);
  });

  it('reuses a valid UUIDv7 _hx_id without a Set-Cookie', async () => {
    const { flags } = await setup();
    const id = uuidv7();
    const v = await flags.visitor(req({ cookie: `a=1; _hx_id=${id}; b=2` }));
    expect(v.enrolled).toBe(true);
    expect(v.visitorId).toBe(id);
    expect(v.setCookie).toEqual([]);
  });

  it('replaces an invalid _hx_id (not a UUIDv7)', async () => {
    const { flags } = await setup();
    for (const bad of ['nope', '3b241101-e2bb-4255-8caf-4136c566a962', uuidv7().toUpperCase()]) {
      const v = await flags.visitor(req({ cookie: `_hx_id=${bad}` }));
      expect(v.visitorId).toMatch(V7);
      expect(v.visitorId).not.toBe(bad);
      expect(v.setCookie).toHaveLength(1);
    }
  });

  it('finds the country header whatever the case of its name', async () => {
    const { flags } = await setup();
    const v = await flags.visitor({ headers: { 'CloudFront-Viewer-Country': 'US' } });
    expect(v.mode).toBe('full');
  });

  it('a repeated country header names no country', async () => {
    const { flags } = await setup();
    const v = await flags.visitor({ headers: { 'cloudfront-viewer-country': ['US', 'US'] } });
    expect(v.mode).toBe('consent_required');
    expect(v.setCookie).toEqual([]);
  });

  it('honours a custom country header', async () => {
    const { flags } = await setup({ flags: { countryHeader: 'X-Country' } });
    expect((await flags.visitor(req({ 'x-country': 'DE' }))).mode).toBe('consent_required');
    expect((await flags.visitor(req({ ...DE, 'x-country': 'US' }))).mode).toBe('full');
  });

  it('fails closed without a valid policy: no cookie, not enrolled, policyErrors counted', async () => {
    const { flags } = await setup({ policy: false });
    const v = await flags.visitor(req({ 'cloudfront-viewer-country': 'US' }));
    expect(v.mode).toBe('consent_required');
    expect(v.enrolled).toBe(false);
    expect(v.setCookie).toEqual([]);
    expect(flags.stats().policyErrors).toBe(1);
    // with a=1 the visitor consented, so the id is still allowed
    const c = await flags.visitor(req({ cookie: consent(true) }));
    expect(c.enrolled).toBe(true);
  });

  it('fails closed with the built-in (empty) keyring when no policyKeys are given', async () => {
    const { flags } = await setup({ flags: { policyKeys: {} } });
    expect((await flags.visitor(req({ 'cloudfront-viewer-country': 'US' }))).enrolled).toBe(false);
  });

  it('evaluates with tracking off: zero messages at the receiver', async () => {
    const { r, flags } = await setup();
    const id = idIn(flags, 'B');
    const v = await flags.visitor(req({ cookie: `_hx_id=${id}` }));
    expect(v.evaluator.getVariant('AB-1')).toBe('B');
    expect(v.evaluator.isOn('new-checkout')).toBe(true);
    v.evaluator.track('AB-1');
    await r.analytics.flush({ timeout: 1000 });
    expect(r.delivered()).toHaveLength(0);
    expect(flags.stats().exposures).toBe(0);
  });

  it('puts caller attributes into the evaluation but never lets them set visitor_id', async () => {
    const { flags } = await setup();
    const v = await flags.visitor(req(DE), { attributes: { plan: 'pro', visitor_id: uuidv7() } });
    expect(v.enrolled).toBe(false);
    expect(v.bootstrap().attributes).toEqual({ plan: 'pro' });
    expect(v.evaluator.getVariant('AB-1')).toBeUndefined();
  });
});

describe('visitor: the mode of a country (shared vectors)', () => {
  const cases = loadPolicyModes();
  it.each(cases.map((c) => [c.name, c] as const))('%s', async (_name, c) => {
    const { flags } = await setup({ policy: c.policy });
    const headers = c.country === null ? {} : { 'cloudfront-viewer-country': c.country };
    const id = uuidv7();
    const visit = (cookie: string) =>
      flags.visitor({ headers: { ...headers, cookie }, url: '/pricing' });

    const undecided = await visit('');
    expect(undecided.mode).toBe(c.mode);
    expect(undecided.enrolled).toBe(c.mode === 'full');
    expect(undecided.setCookie).toHaveLength(c.mode === 'full' ? 1 : 0);
    // an identifier from before is ignored where it could not be issued now
    expect((await visit(`_hx_id=${id}`)).visitorId).toBe(c.mode === 'full' ? id : undefined);
    // the visitor's own decision counts in every mode
    const agreed = await visit(consent(true));
    expect([agreed.mode, agreed.enrolled]).toEqual([c.mode, true]);
    const refused = await visit(`${consent(false)}; _hx_id=${id}`);
    expect([refused.mode, refused.enrolled]).toEqual([c.mode, false]);
    expect(refused.setCookie).toEqual([]);
  });
});

describe('visitor: bootstrap', () => {
  it('carries the browser configuration and the hint', async () => {
    const { flags } = await setup({ flags: { browserFlagsHost: 'https://cdn.example/flags/v1' } });
    const id = idIn(flags, 'B');
    const v = await flags.visitor(req({ cookie: `_hx_id=${id}` }), { attributes: { plan: 'pro' } });
    expect(v.bootstrap().assigned).toEqual({});
    v.evaluator.getVariant('AB-1');
    expect(v.bootstrap()).toEqual({
      client_key: CLIENT_KEY,
      flags_host: 'https://cdn.example/flags/v1',
      payload_version: '17',
      attributes: { plan: 'pro' },
      assigned: { 'AB-1': 'B' },
      enrolled: true,
      source: 'server',
    });
  });

  it('never embeds a unit attribute, even when enrolled (CDN-cached pages)', async () => {
    const { flags } = await setup();
    const v = await flags.visitor(req(), {
      attributes: { plan: 'pro', user_id: 'u1', account_id: 'a1', visitor_id: 'x' },
    });
    expect(v.enrolled).toBe(true);
    expect(v.bootstrap().attributes).toEqual({ plan: 'pro' });
    expect(v.bootstrapScript()).not.toContain(v.visitorId);
  });

  it('flags_host defaults to flagsHost', async () => {
    const { r, flags } = await setup();
    expect((await flags.visitor(req())).bootstrap().flags_host).toBe(r.server.flagsHost);
  });

  it('payload_version is null when the client has no payload (M1)', async () => {
    const { flags } = await setup({ publish: false });
    const v = await flags.visitor(req());
    expect(v.bootstrap().payload_version).toBeNull();
    expect(v.evaluator.getVariant('AB-1')).toBeUndefined();
    expect(v.evaluator.getValue('new-checkout', 'fallback')).toBe('fallback');
  });
});

describe('visitor: QA forcing (D10, M2)', () => {
  async function aVisitor(extra: Partial<FlagsOptions> = {}) {
    const s = await setup({ flags: extra });
    const id = idIn(s.flags, 'A');
    return { ...s, id, cookie: `_hx_id=${id}` };
  }

  it('hx_force in the query forces the variant, sets the cookie, and lands in forced', async () => {
    const { r, flags, cookie } = await aVisitor();
    const v = await flags.visitor(req({ cookie }, '/p?hx_force=AB-1%3AB&x=1'));
    expect(v.evaluator.getVariant('AB-1')).toBe('B');
    expect(v.evaluator.isOn('new-checkout')).toBe(true);
    expect(v.setCookie).toEqual(['_hx_force=AB-1%3AB; Max-Age=86400; Path=/; SameSite=Lax']);
    expect(v.bootstrap().forced).toEqual({ 'AB-1': 'B' });
    await r.analytics.flush({ timeout: 1000 });
    expect(r.delivered()).toHaveLength(0);
  });

  it('an empty hx_force clears the cookie and the cookie force', async () => {
    const { flags, cookie } = await aVisitor();
    const v = await flags.visitor(req({ cookie: `${cookie}; _hx_force=AB-1%3AB` }, '/p?hx_force='));
    expect(v.evaluator.getVariant('AB-1')).toBe('A');
    expect(v.setCookie).toEqual(['_hx_force=; Max-Age=0; Path=/; SameSite=Lax']);
    expect(v.bootstrap()).not.toHaveProperty('forced');
  });

  it('the _hx_force cookie forces without setting anything', async () => {
    const { flags, cookie } = await aVisitor();
    const v = await flags.visitor(req({ cookie: `${cookie}; _hx_force=AB-1%3AB` }));
    expect(v.evaluator.getVariant('AB-1')).toBe('B');
    expect(v.setCookie).toEqual([]);
    expect(v.bootstrap().forced).toEqual({ 'AB-1': 'B' });
  });

  it('the X-Hx-Force header works outside prod and lands in forced (header-only, M2)', async () => {
    for (const environment of [undefined, 'staging']) {
      const { flags, cookie } = await aVisitor(environment ? { environment } : {});
      const v = await flags.visitor(req({ cookie, 'x-hx-force': 'AB-1:B' }));
      expect(v.evaluator.getVariant('AB-1')).toBe('B');
      expect(v.bootstrap().forced).toEqual({ 'AB-1': 'B' });
      expect(v.setCookie).toEqual([]);
    }
  });

  it('the X-Hx-Force header is ignored in prod and production', async () => {
    for (const environment of ['prod', 'production']) {
      const { flags, cookie } = await aVisitor({ environment });
      const v = await flags.visitor(req({ cookie, 'x-hx-force': 'AB-1:B' }));
      expect(v.evaluator.getVariant('AB-1')).toBe('A');
      expect(v.bootstrap()).not.toHaveProperty('forced');
    }
  });

  it('ignores malformed values; unknown experiments are kept in forced but force nothing', async () => {
    const { flags, cookie } = await aVisitor();
    const v = await flags.visitor(req({ cookie }, '/p?hx_force=AB-99%3AB%2Cjunk'));
    expect(v.evaluator.getVariant('AB-1')).toBe('A');
    expect(v.bootstrap().forced).toEqual({ 'AB-99': 'B' });
    const bad = await flags.visitor(req({ cookie }, '/p?hx_force=junk'));
    expect(bad.bootstrap()).not.toHaveProperty('forced');
    expect(bad.setCookie).toEqual([]);
  });
});

describe('visitor: one snapshot per visitor (M1)', () => {
  it('a refresh after the visitor is built changes neither the evaluator nor the bootstrap', async () => {
    const { r, flags } = await setup();
    const id = idIn(flags, 'A');
    const v = await flags.visitor(req({ cookie: `_hx_id=${id}` }));
    r.server.setPayload(CLIENT_KEY, payload({ version: '18', rules: [rule({ weights: [0, 1] })] }));
    await flags.refresh();
    expect(flags.evaluator({ anonymousId: id, tracking: false }).getVariant('AB-1')).toBe('B');
    expect(v.evaluator.getVariant('AB-1')).toBe('A');
    expect(v.bootstrap().payload_version).toBe('17');
    expect(v.bootstrap().assigned).toEqual({ 'AB-1': 'A' });
  });

  it('a first payload arriving mid-render keeps the null handoff and the defaults', async () => {
    const { r, flags } = await setup({ publish: false });
    const v = await flags.visitor(req());
    r.server.setPayload(CLIENT_KEY, payload());
    await flags.refresh();
    expect(v.evaluator.getVariant('AB-1')).toBeUndefined();
    expect(v.evaluator.getValue('new-checkout', 'fallback')).toBe('fallback');
    expect(v.bootstrap().payload_version).toBeNull();
    expect(v.bootstrap().assigned).toEqual({});
  });
});

describe('visitor: bootstrap enrolled (M2)', () => {
  it('is true for an allowed request', async () => {
    const { flags } = await setup();
    const v = await flags.visitor(req({ 'cloudfront-viewer-country': 'US' }));
    expect(v.bootstrap().enrolled).toBe(true);
    expect(v.bootstrapScript()).toContain('"enrolled":true');
  });

  it('is false for a consent-required request without consent', async () => {
    const { flags } = await setup();
    const v = await flags.visitor(req(DE));
    expect(v.enrolled).toBe(false);
    expect(v.bootstrap().enrolled).toBe(false);
    expect(v.bootstrapScript()).toContain('"enrolled":false');
  });
});

describe('visitor: bootstrapScript', () => {
  it('escapes markup and line separators inside the JSON', async () => {
    const { flags } = await setup();
    const v = await flags.visitor(req(), {
      attributes: { note: `</script><!-- & ${LS} ${PS} >` },
    });
    const script = v.bootstrapScript();
    expect(script.startsWith('<script>self.__hxf=Object.assign(self.__hxf||{},{')).toBe(true);
    expect(script.endsWith('});</script>')).toBe(true);
    const inner = script.slice('<script>'.length, -'</script>'.length);
    for (const bad of ['<', '>', '&', LS, PS]) expect(inner).not.toContain(bad);
    expect(inner).toContain('\\u003c/script\\u003e');
    // the escaped JSON round-trips to the same bootstrap
    const self: { __hxf?: Record<string, unknown> } = {};
    runInNewContext(inner, { self });
    expect(self.__hxf).toEqual(JSON.parse(JSON.stringify(v.bootstrap())));
  });

  it('merges into an existing configuration instead of replacing it', async () => {
    const { flags } = await setup();
    const v = await flags.visitor(req());
    const self: { __hxf?: Record<string, unknown> } = {
      __hxf: { poll_interval_ms: 5, source: 'x' },
    };
    runInNewContext(v.bootstrapScript().replace(/^<script>|<\/script>$/g, ''), { self });
    expect(self.__hxf?.poll_interval_ms).toBe(5);
    expect(self.__hxf?.client_key).toBe(CLIENT_KEY);
    expect(self.__hxf?.source).toBe('server');
  });
});
