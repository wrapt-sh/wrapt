import { useEffect, useState } from 'react';

/** `value` once it has stayed the same for `ms` milliseconds (a search box that waits for a pause). */
export function useDebounced<T>(value: T, ms: number): T {
  const [settled, setSettled] = useState(value);
  useEffect(() => {
    const timer = setTimeout(() => {
      setSettled(value);
    }, ms);
    return () => {
      clearTimeout(timer);
    };
  }, [value, ms]);
  return settled;
}

/** How long the repository search waits after the last key before it asks the server. */
export const REPO_SEARCH_DELAY_MS = 250;
