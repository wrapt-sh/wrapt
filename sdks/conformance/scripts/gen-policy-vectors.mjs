#!/usr/bin/env node
// Regenerates vectors/flags/policy/{public-keys.json,cases.json} with a fresh fictional
// Ed25519 key pair. The private key lives only in this process and is never written.
// Usage: node sdks/conformance/scripts/gen-policy-vectors.mjs

import { generateKeyPairSync, sign } from 'node:crypto';
import { mkdirSync, writeFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

const out = join(dirname(fileURLToPath(import.meta.url)), '..', 'vectors', 'flags', 'policy');
mkdirSync(out, { recursive: true });

const KID = 'policy-example-2026-10';
const { publicKey, privateKey } = generateKeyPairSync('ed25519');
const rawPublic = publicKey.export({ format: 'jwk' }).x;

const b64 = (v) => Buffer.from(v).toString('base64url');
const jws = (header, payloadText, key = privateKey) => {
  const input = `${b64(JSON.stringify(header))}.${b64(payloadText)}`;
  return `${input}.${b64(key ? sign(null, Buffer.from(input), key) : '')}`;
};

const policy = {
  version: 3,
  issued_at: 1793000000,
  expires_at: 1793086400,
  default_mode: 'full',
  modes: { DE: 'consent_required', FR: 'exempt_measurement' },
  consent_cookie: '_hx_consent',
};
const valid = jws({ alg: 'EdDSA', kid: KID }, JSON.stringify(policy));
const now = policy.issued_at + 3600;
const signed = (doc) => jws({ alg: 'EdDSA', kid: KID }, JSON.stringify(doc));
const fail = (name, token, reason, at = now) => ({
  name,
  jws_segments: token.split('.'),
  now: at,
  expect: { ok: false, reason },
});

const [h, p, s] = valid.split('.');
const tamperedPayload = b64(
  JSON.stringify({ ...policy, default_mode: 'consent_required', modes: {} }),
);
const { publicKey: otherPublic, privateKey: otherPrivate } = generateKeyPairSync('ed25519');
void otherPublic;

const cases = [
  { name: 'valid', jws_segments: valid.split('.'), now, expect: { ok: true, policy } },
  {
    name: 'valid-at-issue-time',
    jws_segments: valid.split('.'),
    now: policy.issued_at,
    expect: { ok: true, policy },
  },
  fail('tampered-payload', `${h}.${tamperedPayload}.${s}`, 'signature'),
  fail(
    'signed-by-another-key',
    jws({ alg: 'EdDSA', kid: KID }, JSON.stringify(policy), otherPrivate),
    'signature',
  ),
  fail('truncated-signature', `${h}.${p}.${s.slice(0, -4)}`, 'signature'),
  fail('unknown-kid', jws({ alg: 'EdDSA', kid: 'policy-unknown' }, JSON.stringify(policy)), 'kid'),
  fail('missing-kid', jws({ alg: 'EdDSA' }, JSON.stringify(policy)), 'kid'),
  fail('alg-none', jws({ alg: 'none', kid: KID }, JSON.stringify(policy), null), 'alg'),
  fail('alg-hs256', jws({ alg: 'HS256', kid: KID }, JSON.stringify(policy), null), 'alg'),
  fail('expired', valid, 'expired', policy.expires_at + 1),
  fail('expired-at-the-boundary', valid, 'expired', policy.expires_at),
  fail('two-segments', `${h}.${p}`, 'format'),
  fail('four-segments', `${valid}.x`, 'format'),
  fail('bad-base64url', `${h}.!!!not-base64url!!!.${s}`, 'format'),
  fail('header-not-json', `${b64('not json')}.${p}.${s}`, 'format'),
  fail('payload-not-json', jws({ alg: 'EdDSA', kid: KID }, 'not json'), 'format'),
  fail('payload-bad-default-mode', signed({ ...policy, default_mode: 'always' }), 'format'),
  fail('payload-bad-mode-value', signed({ ...policy, modes: { DE: 'maybe' } }), 'format'),
  fail('payload-lowercase-country', signed({ ...policy, modes: { de: 'full' } }), 'format'),
  fail('payload-three-letter-country', signed({ ...policy, modes: { DEU: 'full' } }), 'format'),
  fail('payload-negative-version', signed({ ...policy, version: -1 }), 'format'),
  fail('payload-fractional-expiry', signed({ ...policy, expires_at: 1793086400.5 }), 'format'),
  fail(
    'payload-missing-consent-cookie',
    signed({ ...policy, consent_cookie: undefined }),
    'format',
  ),
];

writeFileSync(join(out, 'public-keys.json'), `${JSON.stringify({ [KID]: rawPublic }, null, 2)}\n`);
writeFileSync(join(out, 'cases.json'), `${JSON.stringify(cases, null, 2)}\n`);
console.log(`wrote ${cases.length} cases for kid ${KID} to ${out}`);
