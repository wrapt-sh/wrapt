/**
 * "The server has just recorded a visit", apart from the recorder (`visits.ts`): the module SDK
 * exports this, and the recorder reaches the module registry, which is built from the SDK.
 */
const listeners = new Set<(ref: string) => void>();

/**
 * Calls `listener` with each ref the server has just recorded as a visit, so a list of visits on
 * screen (Home's Jump back in, Notes' Recents) reads again; visits have no realtime topic.
 * Returns the unsubscribe.
 */
export function onVisitRecorded(listener: (ref: string) => void): () => void {
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
  };
}

/** For the recorder: one failing listener does not stop the others. */
export function announceVisit(ref: string): void {
  for (const listener of [...listeners]) {
    try {
      listener(ref);
    } catch (error) {
      console.error('A visit listener failed', error);
    }
  }
}
