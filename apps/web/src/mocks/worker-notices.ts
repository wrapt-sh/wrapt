/**
 * Replies to the MSW service worker's notices so its events can end.
 *
 * msw 3.0.3's `mockServiceWorker.js` handles each page message inside `event.waitUntil()` and awaits
 * a reply on a MessagePort for these four notices, but msw's page side never replies to them. Every
 * MOCK_ACTIVATE, KEEPALIVE_REQUEST (one every 5 s), INTEGRITY_CHECK_REQUEST and CLIENT_CLOSE left a
 * message event open, and Chromium stops a service worker whose event stays open for 5 minutes.
 * The restarted worker has lost its in-memory list of mocking pages and passes every request to the
 * network, so the mocks went silent 5 minutes after the first page started them: in the browser
 * test run and in `pnpm dev:mock`.
 *
 * Requests (`REQUEST`) are not notices: msw answers them itself with the mocked response or a
 * passthrough, and an empty reply would break the request.
 */
export const WORKER_NOTICES: ReadonlySet<string> = new Set([
  'MOCKING_ENABLED',
  'KEEPALIVE_RESPONSE',
  'INTEGRITY_CHECK_RESPONSE',
  'CLIENT_CLOSED',
]);

type MessageTarget = Pick<EventTarget, 'addEventListener' | 'removeEventListener'>;

/** Listens on `container` (the page's `navigator.serviceWorker`); returns the remover. */
export function acknowledgeWorkerNotices(container: MessageTarget): () => void {
  const onMessage = (event: Event) => {
    const { data, ports } = event as MessageEvent<unknown>;
    const type: unknown =
      typeof data === 'object' && data !== null ? Reflect.get(data, 'type') : undefined;
    if (typeof type === 'string' && WORKER_NOTICES.has(type)) ports[0]?.postMessage(null);
  };
  container.addEventListener('message', onMessage);
  return () => {
    container.removeEventListener('message', onMessage);
  };
}
