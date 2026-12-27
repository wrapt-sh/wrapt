import { useSyncExternalStore } from 'react';

/** Below Tailwind's `md` (768 px): the phone layout (ADR-0116 section 3). */
export const PHONE_QUERY = '(max-width: 767px)';

function mediaList(): MediaQueryList | undefined {
  if (typeof window === 'undefined' || typeof window.matchMedia !== 'function') return undefined;
  return window.matchMedia(PHONE_QUERY);
}

function subscribe(onChange: () => void): () => void {
  const list = mediaList();
  if (!list) return () => undefined;
  list.addEventListener('change', onChange);
  return () => {
    list.removeEventListener('change', onChange);
  };
}

function snapshot(): boolean {
  return mediaList()?.matches ?? false;
}

/**
 * Whether the viewport is phone-sized. One matchMedia subscription per reader; false where
 * `matchMedia` is missing or does not match (jsdom), so desktop is the default frame.
 */
export function usePhoneLayout(): boolean {
  return useSyncExternalStore(subscribe, snapshot, () => false);
}
