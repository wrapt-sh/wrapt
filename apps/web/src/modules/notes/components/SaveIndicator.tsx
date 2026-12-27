import type { SaveState } from '@wrapt/editor/provider';
import { useState } from 'react';

const LABELS: Record<SaveState, string> = {
  saved: 'Saved',
  saving: 'Saving…',
  offline: 'Offline — changes kept in this tab',
};

/**
 * "Saved", "Saving…" or "Offline — changes kept in this tab" (NTS-FR-32). The polite live region
 * speaks only when the page goes offline and when it comes back; Saving and Saved are not
 * announced, so typing is not interrupted. `leaving` shows "Saving…" while a navigation waits for
 * the server (it never hides an offline state).
 */
export function SaveIndicator({ state, leaving = false }: { state: SaveState; leaving?: boolean }) {
  const [previous, setPrevious] = useState(state);
  const [announcement, setAnnouncement] = useState('');
  if (previous !== state) {
    setPrevious(state);
    if (state === 'offline') setAnnouncement('You are offline. Changes are kept in this tab.');
    else if (previous === 'offline') setAnnouncement('Back online. Your changes are being saved.');
  }
  const shown: SaveState = leaving && state !== 'offline' ? 'saving' : state;
  return (
    // A page at rest says nothing (mockup page bar); the text stays for screen readers.
    <div
      data-slot="save-indicator"
      data-state={shown}
      className={shown === 'saved' ? 'sr-only' : 'mr-2 text-xs whitespace-nowrap text-fg-3'}
    >
      <span>{LABELS[shown]}</span>
      <span role="status" aria-live="polite" data-slot="save-announcement" className="sr-only">
        {announcement}
      </span>
    </div>
  );
}
