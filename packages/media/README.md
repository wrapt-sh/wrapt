# @wrapt/media

`@wrapt/media/player` is the recording player of ADR-0024: a headless `MediaController` (a store
with play, seek, rate, captions, part and fullscreen commands) over a `SourceAdapter` (hls.js,
loaded on demand, where it is supported; native HLS otherwise), plus the React `<Player>` (stage
with overlays, waveform from `peaks.json` with thumbnails on hover, chapters, keys). The module
screen supplies the parts, chapters and timeline URL; `usePlayerController(parts)` makes the
controller and `<Player controller=... />` draws it. The clock mapping between transcript,
absolute and playback time (`transcriptToPlayback`, `playbackToTranscript`) mirrors
`crates/modules/meetings/impl/src/media/clock.rs`, and a test pins the same vectors. Tests: reducer
and clock (unit), controller and UI with a fake media element (dom), real playback of the HLS
fixture in `src/player/__fixtures__/hls/` (browser project).

Grants expire, so the controller takes `refresh` (`usePlayerController(parts, { refresh })`): a 403
on a segment, playlist, captions or sprite makes it fetch the parts again once, swap the sources
and resume at the same time and play state; a second 403 before playback has moved on shows the
error state. `controller.onMoment(fn)` reports the time after a pause and after a seek (never per
tick), for a URL that records the moment with `replaceState`.

`@wrapt/media/console` exports `Console`, the framework-free `ConsoleConnection`, and the
ADR-0053 client/gateway frame types. Import it lazily from a thread screen. xterm and its addons
load and allocate a terminal only after mount; unmount releases the socket, timers and renderer.

```tsx
import { Console } from '@wrapt/media/console';

<Console threadKey="TH-1" />;
```

Optional props: `sshCommand`, `getTicket`, and `screenReaderMode`. Inject `getTicket` from the
shell to reuse its API client and current CSRF state. The default reads bootstrap for CSRF and
posts a console ticket through `@wrapt/api-client/client`. The terminal uses `@wrapt/ui`
styles and tokens, which the host must load. Transport subscribers use `connection.on(event,
listener)`; call `connect()` to start and `dispose()` to release it. `retry()` obtains a fresh
ticket, including after terminal authorization errors. `schedule` and `createWebSocket` are
injectable on the transport for deterministic tests.

```sh
pnpm --filter @wrapt/media lint
pnpm --filter @wrapt/media exec tsc -b
pnpm --filter @wrapt/media exec vitest run --project unit --project dom --maxWorkers=4
pnpm --filter @wrapt/media exec vitest run --project browser --project stories-light --project stories-dark --maxWorkers=1
```

Storybook includes sample output, reported windows, read-only, reconnecting, connection lost
and catching-up states. Its Vitest projects run every story in light and dark with accessibility
checks. Browser fixtures intercept WebSockets with MSW; no gateway or backend is required.
