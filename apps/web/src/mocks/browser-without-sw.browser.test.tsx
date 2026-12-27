import { afterAll, expect, it, vi } from 'vitest';
import { startMockWorker, worker } from './browser';

// A page without the Service Worker API (an insecure context, such as
// `pnpm dev:mock` opened over plain http from another host) must still reach msw's own fallback.
afterAll(() => {
  Reflect.deleteProperty(navigator, 'serviceWorker');
});

it('starts the mocks where the page has no navigator.serviceWorker', async () => {
  Object.defineProperty(navigator, 'serviceWorker', { value: undefined, configurable: true });
  const start = vi.spyOn(worker, 'start').mockResolvedValue(undefined);
  await expect(startMockWorker()).resolves.toBeUndefined();
  expect(start).toHaveBeenCalledOnce();
});
