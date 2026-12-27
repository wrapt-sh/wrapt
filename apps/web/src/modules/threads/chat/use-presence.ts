import { useRef } from 'react';
import { presence } from '../requests';

const PRESENCE_EVERY_MS = 60_000;

/** Returns `ping`: posts `:presence` for the thread, at most once a minute (THR-FR-101). */
export function usePresence(key: string): () => void {
  const last = useRef(0);
  return () => {
    const now = Date.now();
    if (now - last.current < PRESENCE_EVERY_MS) return;
    last.current = now;
    presence(key).catch(() => undefined);
  };
}
