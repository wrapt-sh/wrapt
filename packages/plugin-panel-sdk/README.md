# @wrapt/plugin-panel-sdk

The message protocol between a plugin panel and the Wrapt host page. It is private and source-only, with no runtime dependencies. Two entry points:

- `@wrapt/plugin-panel-sdk` is for panel authors: `connect()` and the typed `PanelClient`.
- `@wrapt/plugin-panel-sdk/host` is for the host page: `createHandshake`, `createHostRouter`, `HostError` and `isAllowedNavigatePath`.

`src/protocol.ts` is the single source of truth for versions, limits, request types and error codes. Both sides import from it.

## How a panel runs

The host renders the panel in an iframe with `sandbox="allow-scripts"` and nothing else: no `allow-same-origin`, so the frame has an opaque origin, no cookies, no storage and no session. A panel cannot call the Wrapt API itself. Everything it needs goes through the host with `client.data` and the other client methods, and the host forwards each request with the viewer's own session. No token, cookie or credential ever appears in a message.

## Panel authors

```ts
import { connect, PanelError } from '@wrapt/plugin-panel-sdk';

const client = await connect(); // rejects with code 'timeout' if the host never says hello

document.documentElement.dataset.theme = await client.theme(); // 'light' | 'dark'
const stop = client.onTheme((theme) => {
  document.documentElement.dataset.theme = theme;
});

const project = await client.project(); // { id, slug, name } | null
await client.resize(document.body.scrollHeight);
await client.navigate('/tasks/T-1'); // Wrapt paths only

try {
  const saved = await client.data.put('notes', 'today', { text: 'hello' });
  const page = await client.data.list('notes', { limit: 20 });
} catch (error) {
  if (error instanceof PanelError && error.code === 'conflict') {
    // somebody wrote first: read again and retry with `ifMatch`
  }
}
```

`connect()` also sends one `ready` request right after the hello, with no payload, so the host knows the panel is alive; it is fire and forget and its answer is ignored. The request types are `ready`, `theme.get`, `project.get`, `resize`, `navigate`, `data.get`, `data.put`, `data.delete` and `data.list`.

Every request rejects with a `PanelError` that has a `code` (`bad_message`, `too_large`, `unknown_type`, `forbidden_path`, `not_found`, `conflict`, `unavailable` or `timeout`) and a `message`. A request times out after 10 seconds. A message may be at most 64 KiB serialized.

## Host side

```ts
import { createHandshake, createHostRouter, HostError } from '@wrapt/plugin-panel-sdk/host';

// On every iframe `load`: close the previous router, then start a new handshake.
const { port, nonce } = createHandshake(iframe.contentWindow);
const router = createHostRouter({
  port,
  nonce,
  handlers: {
    'theme.get': () => Promise.resolve('dark'),
    'data.get': async (payload) => {
      throw new HostError('not_found', 'No such document.');
    },
  },
});
router.push('theme', 'light');
router.close(); // when the frame goes away
```

The router ignores messages with a wrong nonce, answers an unknown type with `unknown_type` and an oversize message with `too_large`, and turns any exception that is not a `HostError` into a generic `unavailable`. The host never trusts `event.origin`: a sandboxed frame reports `"null"`. The handshake relies on the transferred port and the nonce.

## Tests

`pnpm --filter @wrapt/plugin-panel-sdk test`. The tests run in Node with fake ports and windows.
