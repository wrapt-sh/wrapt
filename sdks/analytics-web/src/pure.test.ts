import { webcrypto } from 'node:crypto';
import { describe, expect, it } from 'vitest';
import { parseCampaign } from './campaign.ts';
import { domainLevels } from './cookies.ts';
import { makeToken, signLinker, verifyToken } from './linker.ts';
import { resolvePolicy } from './policy.ts';

const subtle = webcrypto.subtle as unknown as SubtleCrypto;
const ID = '0190a3b4-5c6d-7e8f-9a0b-1c2d3e4f5a6b';

describe('domainLevels', () => {
  it('lists the host and every parent domain, never a bare TLD, IP or port host', () => {
    expect(domainLevels('app.shop.example.com')).toEqual([
      'app.shop.example.com',
      'shop.example.com',
      'example.com',
    ]);
    expect(domainLevels('localhost')).toEqual([]);
    expect(domainLevels('127.0.0.1')).toEqual([]);
  });
});

describe('policy', () => {
  it('prefers the explicit policy, then the prefix, then fails closed', () => {
    const full = { mode: 'full', version: 2 };
    const exempt = { mode: 'exempt_measurement', version: 9 };
    expect(resolvePolicy(full, exempt)).toEqual(full);
    expect(resolvePolicy(undefined, exempt)).toEqual(exempt);
    expect(resolvePolicy({ mode: 'nope', version: 1 }, undefined)).toEqual({
      mode: 'consent_required',
      version: 0,
    });
    expect(resolvePolicy(undefined, { mode: 'full', version: -1 })).toEqual({
      mode: 'consent_required',
      version: 0,
    });
  });
});

describe('campaign', () => {
  it('maps utm_* and ref, and collects click ids', () => {
    expect(parseCampaign('?utm_source=a&utm_campaign=b&ref=c&gclid=g&other=1')).toEqual({
      source: 'a',
      name: 'b',
      ref: 'c',
      click_ids: { gclid: 'g' },
    });
    expect(parseCampaign('?x=1')).toBeUndefined();
  });
});

describe('linker', () => {
  it('signs the first 16 hex chars of HMAC-SHA-256 and verifies freshness and signature', async () => {
    const now = Date.parse('2026-10-26T10:00:00Z');
    const sig = await signLinker(subtle, ID, now / 1000);
    expect(sig).toMatch(/^[0-9a-f]{16}$/);
    const token = await makeToken(subtle, ID, now);
    expect(token).toBe(`${ID}.${now / 1000}.${sig}`);
    expect(await verifyToken(subtle, token, now + 119_000)).toBe(ID);
    expect(await verifyToken(subtle, token, now + 121_000)).toBeUndefined();
    expect(await verifyToken(subtle, `${ID}.${now / 1000}.0000000000000000`, now)).toBeUndefined();
    expect(await verifyToken(subtle, 'garbage', now)).toBeUndefined();
    expect(await verifyToken(subtle, `not-a-uuid.${now / 1000}.${sig}`, now)).toBeUndefined();
  });
});
