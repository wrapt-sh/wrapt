import { useSyncExternalStore } from 'react';
import { onCardFaceResolverChange } from '../find/card-face';

let version = 0;

function subscribe(notify: () => void): () => void {
  return onCardFaceResolverChange(() => {
    version += 1;
    notify();
  });
}

/** A number that changes whenever the card face resolver is replaced (an entity changed). */
export function useCardFaceVersion(): number {
  return useSyncExternalStore(
    subscribe,
    () => version,
    () => version,
  );
}
