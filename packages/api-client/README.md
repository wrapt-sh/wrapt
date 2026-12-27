# @wrapt/api-client

The Wrapt API client package. It is private and source-only, with one runtime dependency, `openapi-fetch` (the typed REST client). Everything the browser needs to talk about entities and the API without owning a second copy of the rules lives here: the entity reference grammar (`@wrapt/api-client/refs`), the REST client (`@wrapt/api-client/client`, ADR-0004) on top of the generated types in `src/generated/`, the query helpers and provisional platform DTOs (`./query`, `./platform`) and the realtime client (`./realtime`, ADR-0021), each with its own subpath export. Nothing here imports the router or the app, and nothing imports React except the `./realtime/react` subpath.

## Refs

`src/refs/` is a TypeScript port of `crates/platform/core/src/refs.rs` (ADR-0008): same parse order, same error kinds.

```ts
import {
  parseRef,
  formatRef,
  refIdentity,
  parseTextRef,
  formatTextRef,
  refUrl,
} from '@wrapt/api-client/refs';

const r = parseRef('m-41@100s'); // { ok: true, value: { type: 'key', prefix: 'M', number: 41, anchor: ... } }
formatRef(r.value); // 'M-41@01:40'
refIdentity(r.value); // 'M-41' (anchors are not identity)
refUrl('M-41', { t: 754 }); // '/r/M-41?t=754'
```

- `parseRef(text)` returns `{ ok: true, value }` or `{ ok: false, error: kind, offset? }` (`kind` is a `RefParseErrorKind`); the value is a `KeyRef` (`PREFIX-n`, optional `/child`, optional anchor) or an `ExternalRef` (`namespace:id`, for example `stripe:acme:cus_123`). `parseTextRef` reads the `[[ref|label]]` text form.
- `formatRef` and `formatTextRef` give the canonical text (prefix upper-cased, time anchors as `mm:ss`); `refIdentity` drops the anchor.
- `refUrl(ref, { t, origin })` builds the shell's link, `/r/<ref>` (with `?t=<seconds>`; a malformed ref gives a `/r/` link that resolves to Not found, never a throw); the app's `EntityLink`, the `/r/` route and the palette all use it.
- Apps and modules reach it through `@/shell/sdk`, which re-exports the functions and types; there is no other implementation in the web app.

**Vectors.** The Rust export `crates/platform/core/testdata/refs-grammar.json` (`cargo xtask refs-grammar`, ADR-0008) is the source. `src/refs/vectors.test.ts` reads it at run time and checks every parse and text case against the TypeScript port, plus its regexes. `src/refs/vectors.json` is the TypeScript-only supplement: Unicode whitespace in labels, code-point label length, limits and error offsets, which the export lacks. A supplement input may also appear in the export only when the case asserts a field the export lacks (an `offset`), and its result must then agree with the export; any other shared input fails the test as a duplicate.

## Subpaths

| Subpath                              | Contents                                                                                                                                                                                                                                                                                                           |
| ------------------------------------ | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `@wrapt/api-client/refs`             | The entity reference grammar (above)                                                                                                                                                                                                                                                                               |
| `@wrapt/api-client/client`           | The typed REST client over the generated OpenAPI types: `createApiClient`, `isProblem`, and the `Paths`, `Problem` and `ErrorCode` types (below)                                                                                                                                                                   |
| `@wrapt/api-client/query`            | Query key builders and `parseQueryKey` (`[scope, 'entity', ref]`, `[scope, 'list', collection, params]`, `[scope, 'aux', name, params]`), list-row helpers (`replaceRow`, `removeRow`, `rowRef`, `listRows`), `newIdempotencyKey()` (ULID), `ApiError` with `toApiError`, `unwrap`, `isNoStore`, `parseRetryAfter` |
| `@wrapt/api-client/platform`         | Platform DTOs (bootstrap, `/me`, sessions, tokens, preferences, admin users), the provisional Threads routes in `PlatformPaths` (AG6b, removed when AG6a's schema lands), `PROVISIONAL_PATHS`, `AUTH_ROUTES`                                                                                                       |
| `@wrapt/api-client/realtime`         | `RealtimeClient` (ADR-0005 socket: subscriptions, scheduler, coverage, reconnect), `attachToQueryClient`, `StreamStore` and `sharedStream` (one buffer per topic, kept through the 30 s linger; status `forbidden` after a revocation), the typed frames, `parseServerFrame` and the topic helpers. No React       |
| `@wrapt/api-client/realtime/react`   | `RealtimeProvider`, `useRealtimeClient`, `useConnectionState`, `useStream`. **The one React-dependent subpath** (React is an optional peer dependency)                                                                                                                                                             |
| `@wrapt/api-client/realtime/testing` | Test-only: `createMockRealtimeServer`, `MockWebSocket` and frame builders. Never imported by app code outside tests and `src/mocks/`                                                                                                                                                                               |

`@tanstack/query-core` is a peer dependency of `./realtime` (the bridge) and is never imported from `@tanstack/react-query` here.

### Realtime in one paragraph

`new RealtimeClient({ url, client: 'web/<release>', resumeFeedSeq })`, then `attachToQueryClient(queryClient, client, registry, options)`, then `client.connect()` (nothing is sent or opened before it, so the app can restore its cache first and call `attachment.holdTopicsFor(restoredKeys)`). The client sends at most 15 frames per second, batches every subscription into the `hello`, reference-counts topics (`unsub` 30 s after the last holder leaves) and tracks coverage (`whenCovered`, `onCovered`). The bridge subscribes the topics of observed queries and applies `change`, `notify`, `resync` and `error` frames to the cache as ADR-0021 §2 describes. In tests, pass `server.WebSocket` of `createMockRealtimeServer()` as the `WebSocket` option and a fake clock.

## Files

`@wrapt/api-client/files` exports `uploadFile` and `UploadError` (WK1b E1, ADR-0014).
Pass `{ file, ownerRef, purpose, request, onProgress?, signal? }`, where `request` is the
SDK's `moduleRequest`; the result is the generated `FileMeta`. All API calls use that
transport. Presigned PUTs use XHR (`createXHR` is injectable) and report `{ loaded, total }`
bytes. Single uploads include a Web Crypto SHA-256; multipart uploads follow the server's
part size with at most four parts in flight. An expired part URL is refreshed once.

A failed connection triggers one automatic resume from server state, skipping stored parts.
For a later retry, pass `uploadId: error.uploadId` with the original file. Completion conflicts
and lost responses first read the file metadata, then pending upload state; recovery retries
completion at most three times, each with a new idempotency key. Cancellation stops queued
work and aborts active PUTs. Errors carry `kind`, `status` and, once known, `uploadId`:
`too_large`, `forbidden`, `quarantined`, `expired` (upload again), `aborted`, `network`, `server`.

## REST client and generated types

`src/generated/schema.ts` is generated by openapi-typescript from an OpenAPI 3.1 document and is committed; never edit it by hand (ESLint ignores it, Prettier formats it). Until KR10 moves the document to the server's own, the input is the fixture API's `crates/fixtures/widgets/openapi.json`.

- `pnpm --filter @wrapt/api-client openapi:gen` regenerates the file.
- `pnpm --filter @wrapt/api-client openapi:check` regenerates into a temporary file and fails when it differs from the committed one, or the committed one is missing. CI runs it in the `checks` job of `web.yml` before the typecheck.

`@wrapt/api-client/client` wraps `openapi-fetch` over the generated `paths`:

```ts
import { createApiClient, isProblem } from '@wrapt/api-client/client';

const api = createApiClient({
  baseUrl: 'https://wrapt.example',
  client: 'web/1.0.0', // sent as Harness-Client
  csrfToken: () => readCsrfCookie(), // sent as X-CSRF-Token on unsafe methods
});
const { data, error } = await api.GET('/api/v1/widgets/{key}', {
  params: { path: { key: 'WG-12' } },
});
if (isProblem(error)) console.log(error.code); // 'not_found', ...
```

- On every method except GET, HEAD and OPTIONS the client sets `X-CSRF-Token` (when the getter returns a token) and `Content-Type: application/json` when none is set; ADR-0009 requires the token and origin on every unsafe cookie request and a JSON type whenever it has a body.
- Exports: `createApiClient`, `isProblem`, and the types `ApiClient`, `ApiClientOptions`, `Paths`, `Problem`, `ErrorCode`.
- It holds no React, router or data-layer code; those belong to ADR-0021.

## Commands

Run from the repository root.

| Command                                         | What it does                                |
| ----------------------------------------------- | ------------------------------------------- |
| `pnpm --filter @wrapt/api-client test`          | Run every test project                      |
| `pnpm --filter @wrapt/api-client test:unit`     | Run the `unit` and `dom` projects only      |
| `pnpm --filter @wrapt/api-client lint`          | Lint the package                            |
| `pnpm --filter @wrapt/api-client openapi:gen`   | Regenerate `src/generated/schema.ts`        |
| `pnpm --filter @wrapt/api-client openapi:check` | Fail when the generated file is out of date |
