# @wrapt/flags-web

Browser module of the Wrapt feature flags and experiments SDK (ADR-0071). Private to the
workspace. Evaluation is `@wrapt/flags-core` (the vendored GrowthBook core); the module adds payload
loading and refresh, the server hand-off, the anti-flicker guard, QA forcing and sticky bucketing on
top of the first-party tracker (`@wrapt/analytics-web`). Exposures are `experiment_exposure` track
events sent through the tracker, so its consent gate and identity rules apply.

## Builds

| File                | What                                            | Use                                                                                      |
| ------------------- | ----------------------------------------------- | ---------------------------------------------------------------------------------------- |
| `dist/x.js`         | the module alone (IIFE); registers with `hx`    | loaded on demand: `hx.init({..., flags: true})` injects `{apiHost}/x.js`                 |
| `dist/sx.js`        | the tracker (`s.js`) and the module in one file | client-side experiments: inline it in `<head>` so the guard runs before the body renders |
| `dist/esm/index.js` | `createFlagsModule(config?)`                    | npm users: `hx.use(createFlagsModule({...}))`                                            |

`pnpm --filter @wrapt/analytics-web build && pnpm --filter @wrapt/flags-web build`, then
`pnpm --filter @wrapt/flags-web size` (gzip sizes against the 12 KB design goal; a report, never a
gate). The Playwright suite (`test:e2e`) needs both builds.

## API: `hx.flags`

`hx.use(module)` exposes the module as `hx.flags` (a `WebModule.api`; a module name that is an `hx`
method is refused).

| Call                                   | Returns                                                                                                                                  |
| -------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------- |
| `ready()`                              | a promise that resolves after the first payload attempt, successful or not                                                               |
| `isOn(key)`, `getValue(key, fallback)` | the flag value; the fallback before a payload is in, when the visitor is not enrolled, or on an unassigned render                        |
| `getVariant(experimentKey)`            | the variation key (`'A'`, `'B'`, ...), or `undefined` when the visitor is not in the experiment                                          |
| `track(experimentKey)`                 | logs the exposure of an experiment the server rendered; queued until the payload and the visitor id are in                               |
| `setAttributes(attrs)`                 | caller attributes for targeting conditions (`visitor_id`, `user_id`, `account_id` are ignored: the ids come from the tracker)            |
| `stats()`                              | the engine counters plus `unassignedRender`, `payloadVersion`, `fetches`, `fetchErrors`, `refreshes`, `guardTimeouts`, `guardSuppressed` |

Call `isOn`/`getValue`/`getVariant` after `await hx.flags.ready()`; before that they return the
fallback and log nothing (only `track` is queued).

## Configuration: `self.__hxf`

Read once when the module is set up (an object passed to `createFlagsModule(config)` wins over it).
A server or edge render writes the hint fields with the generated `bootstrapScript()` of
`@wrapt/flags-node`, which **merges** into whatever the page already put in `self.__hxf`.

| Field                      | Meaning                                                                                                                                                                                                |
| -------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `client_key`, `flags_host` | where payloads live: `{flags_host}/{client_key}.json`                                                                                                                                                  |
| `payload`                  | an inline payload (client-side fallback); no fetch for the first load                                                                                                                                  |
| `payload_version`          | the version the server rendered with: loaded from `{flags_host}/{client_key}/{payload_version}.json`; `null` means the server had no payload, so this page view serves fallbacks only and logs nothing |
| `attributes`               | the caller's attributes from the render (never unit ids)                                                                                                                                               |
| `assigned`, `source`       | the hand-off hint: experiment key to the variation the server rendered, and who rendered (`server` or `edge`)                                                                                          |
| `forced`                   | QA forcing the server accepted (experiment key to variation key); forced results never log an exposure                                                                                                 |
| `poll_interval_ms`         | refresh period while the page is visible; default 30,000; 0 turns it off                                                                                                                               |
| `guard_timeout_ms`         | anti-flicker window; default and maximum 300                                                                                                                                                           |

Payload loading order: inline `payload`; else `payload_version` (immutable object); else the latest
object (fetched with `cache: 'no-cache'`). While the page is visible the latest object is re-fetched
every `poll_interval_ms`; polling pauses while hidden and runs at once on becoming visible when the
last fetch is stale. A newer payload applies to later evaluations (a kill switch needs no reload);
exposures already sent stay. The hand-off hint applies only while the evaluation payload is the
bootstrap's version.

## Server-rendered pages: the one-line template call

Evaluate first, then emit the bootstrap (it carries what was assigned), then tell the browser to log
the exposure of what the server rendered. The call must work whether the module is in the combined
build or loads later, so use the queue snippet; the module drains it when it is set up and then
accepts further pushes:

```html
<script>
  (self.hxfq = self.hxfq || []).push(['track', 'AB-14']);
</script>
```

With `sx.js` (synchronous, `hx.flags` exists when the template runs) this works too:

```html
<script>
  hx.flags.track('AB-14');
</script>
```

A server render never logs. If the visitor is not enrolled (no `_hx_id`, consent required), the
render serves the control and the browser logs nothing.

## Client-side experiments and the anti-flicker guard

```html
<head>
  <script>
    self.__hxf = {
      client_key: 'sdk-web-example',
      flags_host: 'https://flags.example.com/flags/v1',
    };
  </script>
  <script src="/_hx/sx.js"></script>
  <!-- or inline it -->
  <script>
    hx.init({ key: 'pk_example' });
  </script>
</head>
<body>
  <div data-hx-exp="AB-14" data-hx-variant="A">Control</div>
  <div data-hx-exp="AB-14" data-hx-variant="B">Treatment</div>
</body>
```

When the module is set up it adds a class on `<html>` and one style rule that hides `[data-hx-exp]`.
Once the payload is loaded and the visitor id is known (or device use is not allowed, so the visitor
is not enrolled) it shows the elements whose `data-hx-variant` is the assigned variant (`A`, the
control, when not enrolled), hides the others with `hidden`, removes the class and logs the exposure
of each shown experiment. If that has not happened within 300 ms it shows the `A` elements and logs
**no** exposure for those experiments for this page view, even if evaluation finishes later.

## QA forcing

`?hx_force=AB-14:B[,AB-15:A]` forces those variants and writes the `_hx_force` cookie for a day
(an empty value clears it). The browser forces the union of `forced`, the cookie and the parameter.
Forced experiments never log an exposure.

## Sticky bucketing

Experiments opt in with `disableStickyBucketing: false` in the payload. The module then keeps
assignments in `_hx_sb_*` cookies (GrowthBook's document format) only while the tracker allows device
use, never for evaluations that follow a server hint, and deletes every `_hx_sb_*` cookie when device
use stops (consent withdrawn).
