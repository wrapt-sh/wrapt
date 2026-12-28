# @wrapt/flags-node

Node server SDK for Wrapt feature flags and experiments (ADR-0071). Private to the workspace.
Evaluation is `@wrapt/flags-core`; exposures travel through `@wrapt/analytics-node`.

## Product code (tracking on)

```ts
import { Analytics } from '@wrapt/analytics-node';
import { Flags } from '@wrapt/flags-node';

const analytics = new Analytics({ writeKey: 'wk_example', host: 'https://collect.example' });
const flags = new Flags({
  clientKey: 'sdk-server-example', // a server client key
  flagsHost: 'https://flags.example/flags/v1',
  analytics,
});
await flags.ready(); // after the first fetch, successful or not

// Evaluators are cheap and per request: they snapshot the payload when created.
const ev = flags.evaluator({ userId: 'u1', anonymousId: '<uuidv7>' });
if (ev.isOn('new-checkout')) {
  /* ... */
}
```

`accountId` defaults to the account remembered by `analytics.group(...)`. Exposures
(`experiment_exposure`, `source: server`) need a user or anonymous id; otherwise they are dropped and
counted in `stats().exposureNoIdentity`. Before any payload every call returns the caller's default.
The payload is polled every `pollIntervalMs` (30 s) with `If-None-Match`; failures keep the last good
payload (`stats().fetchErrors`, `payloadErrors`). Call `flags.close()` to stop polling.

## Server-rendered web pages (tracking off)

Use an instance configured with the site's **browser** client key, so the server and the browser
evaluate the same payload. Set `apiHost` (serves `/_hx/policy`) and, behind CloudFront, nothing else.

```ts
import express from 'express';
import { Flags, hxFlagsExpress } from '@wrapt/flags-node';

const flags = new Flags({
  clientKey: 'sdk-web-example', // the BROWSER client key
  flagsHost: 'https://flags.example/flags/v1',
  apiHost: 'https://collect.example',
  analytics,
  environment: 'staging', // `prod` turns the X-Hx-Force header off
});

const app = express();
app.use(hxFlagsExpress(flags));
app.get('/', (_req, res) => {
  const v = res.locals.hxFlags; // Visitor
  const variant = v.evaluator.getVariant('AB-14') ?? 'A';
  res.send(`<!doctype html><head>${v.bootstrapScript()}</head><body>${variant}</body>`);
});
```

The helper applies the issuer rule of ADR-0068: the country header (`cloudfront-viewer-country`)
selects the collection mode from the signed policy, and an `_hx_id` cookie is issued or reused only
when the mode and the `_hx_consent` mirror allow it. Otherwise there is no cookie, the visitor is not
enrolled and sees the default. With no valid policy every country is `consent_required`. The
built-in keyring is empty until DT3 issues the production key; pass `policyKeys: {kid: base64url
raw Ed25519 key}` meanwhile.

A country without an entry in the policy gets its `default_mode`. An **unknown** country gets the
strictest mode anywhere in the policy, `default_mode` included: no header, a value that is not two
ASCII letters (Cloudflare sends `T1` for Tor), `XX` or `ZZ`. So if your proxy does not pass the
country on (`countryHeader` names another header), one country that requires consent makes everybody
wait for consent. Upper and lower case, and spaces around the value, make no difference.

Server renders never log exposures; the browser module does, using
`bootstrap()` (`assigned`, `forced`, `payload_version`). `bootstrap().attributes` holds the caller's
attributes only, never a unit id.

QA forcing: `?hx_force=AB-14:B` (sets the `_hx_force` cookie for a day; an empty value clears it),
the cookie, and the `X-Hx-Force` header outside `prod`/`production`.
