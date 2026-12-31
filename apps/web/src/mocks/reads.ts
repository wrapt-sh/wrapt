import { getDataLayer } from '@/data/current';

/**
 * What the page is still waiting for, for the picture tests (`visual/loaded.ts`).
 */
export interface MockReads {
  /** Requests without an answer, and reads of the data layer that have not ended. */
  waiting: number;
  /** Requests that have ended since the page opened. */
  ended: number;
}

declare global {
  interface Window {
    wraptMockReads?: () => MockReads;
  }
}

/**
 * The reads of the data layer. A read may wait up to 500 ms for its realtime topic before it sends
 * its request (`COVERAGE_WAIT_MS`), so the requests alone would look finished too early.
 */
function dataLayerReads(): number {
  try {
    return getDataLayer().queryClient.isFetching();
  } catch {
    return 0; // The sign-in page: there is no data layer yet.
  }
}

/** Counts the page's requests from now on and lets a picture test ask what is still open. */
export function countMockReads(): void {
  let open = 0;
  let ended = 0;
  const send = globalThis.fetch.bind(globalThis);
  globalThis.fetch = async (...request) => {
    open += 1;
    try {
      return await send(...request);
    } finally {
      open -= 1;
      ended += 1;
    }
  };
  window.wraptMockReads = () => ({ waiting: open + dataLayerReads(), ended });
}
