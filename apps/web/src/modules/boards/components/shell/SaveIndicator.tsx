import type { SaveState } from '@wrapt/editor/provider';
import { useState } from 'react';

const LABELS: Record<SaveState, string> = {
  saved: 'Saved',
  saving: 'Saving…',
  offline: 'Offline — changes kept in this tab',
};

/** The offline wording once the device is known to hold the changes (last write succeeded). */
const DEVICE_LABEL = 'Offline — changes kept on this device';

/**
 * "Saved", "Saving…" or "Offline — changes kept in this tab" (on this device when `onDevice`; mockup `.bd-saved`: 12 px, quiet).
 * The polite live region speaks only when the board goes offline and when it comes back; Saving
 * and Saved are not announced, so editing is not interrupted. `leaving` shows "Saving…" while a
 * navigation waits for the server (it never hides an offline state).
 */
export function SaveIndicator({
  state,
  leaving = false,
  onDevice = false,
}: {
  state: SaveState;
  leaving?: boolean;
  /** The offline store is available and its last write succeeded: say "on this device" while offline. */
  onDevice?: boolean;
}) {
  const [previous, setPrevious] = useState(state);
  const [announcement, setAnnouncement] = useState('');
  if (previous !== state) {
    setPrevious(state);
    if (state === 'offline') {
      setAnnouncement(
        onDevice
          ? 'You are offline. Changes are kept on this device.'
          : 'You are offline. Changes are kept in this tab.',
      );
    } else if (previous === 'offline')
      setAnnouncement('Back online. Your changes are being saved.');
  }
  const shown: SaveState = leaving && state !== 'offline' ? 'saving' : state;
  return (
    <div
      data-slot="save-indicator"
      data-state={shown}
      className="ml-2 text-xs whitespace-nowrap text-fg-3"
    >
      <span>{shown === 'offline' && onDevice ? DEVICE_LABEL : LABELS[shown]}</span>
      <span role="status" aria-live="polite" data-slot="save-announcement" className="sr-only">
        {announcement}
      </span>
    </div>
  );
}
