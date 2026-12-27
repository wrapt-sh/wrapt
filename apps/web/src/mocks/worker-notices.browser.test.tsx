import { afterAll, expect, it, vi } from 'vitest';
import { startMockWorker, worker } from './browser';

/*
 * The real msw worker in Chromium: starting the mocks answers the worker's notices on their ports,
 * so its message events end instead of staying open until Chromium stops the worker after 5 minutes
 * (worker-notices.ts; the worker side is covered against the committed script in
 * worker-notices.test.ts).
 */

afterAll(() => worker.stop());

it('answers the INTEGRITY_CHECK_RESPONSE and MOCKING_ENABLED notices of the real worker', async () => {
  const answered: string[] = [];
  // Registered before startMockWorker's listener, so it sees each port before the reply goes out.
  navigator.serviceWorker.addEventListener('message', (event: MessageEvent<unknown>) => {
    const { data } = event;
    const type: unknown =
      typeof data === 'object' && data !== null ? Reflect.get(data, 'type') : undefined;
    const port = event.ports[0];
    if (typeof type !== 'string' || !port) return;
    // Forwards the arguments as given: msw replies with (message, { transfer }).
    const send = port.postMessage.bind(port) as (...args: unknown[]) => void;
    port.postMessage = ((...args: unknown[]) => {
      answered.push(type);
      send(...args);
    }) as MessagePort['postMessage'];
  });
  // No mock session: bootstrap answers 401 (sessionStorage is shared with earlier test files).
  sessionStorage.clear();
  await startMockWorker();
  await vi.waitFor(() => {
    expect(answered).toEqual(
      expect.arrayContaining(['INTEGRITY_CHECK_RESPONSE', 'MOCKING_ENABLED']),
    );
  });
  // Requests are answered by msw with the mocked response, never with an empty acknowledgement.
  const response = await fetch('/api/v1/bootstrap');
  expect(response.status).toBe(401);
  expect(response.headers.get('content-type')).toContain('application/problem+json');
  expect(answered.filter((type) => type === 'REQUEST')).toHaveLength(1);
});
