/**
 * Keystrokes during a cold open (plan 4.8). After Cmd/Ctrl K while the palette chunk
 * is still loading, a capture-phase `keydown` listener on `document` takes every printable key
 * and Backspace (`preventDefault` and `stopPropagation`, so nothing reaches the focused field)
 * into a buffer that becomes the palette's initial query. Esc cancels the pending open and types
 * nothing anywhere. The listener goes when the palette mounts or the open is cancelled.
 */
let buffer = '';
let listener: ((event: KeyboardEvent) => void) | null = null;

export interface ColdOpenHooks {
  /** Whether the palette is still meant to be open. */
  isOpen: () => boolean;
  /** Esc: cancel the pending open. */
  cancel: () => void;
}

const isPrintable = (key: string): boolean => Array.from(key).length === 1;

export function beginColdOpen(hooks: ColdOpenHooks): void {
  endColdOpen();
  const onKeyDown = (event: KeyboardEvent) => {
    if (!hooks.isOpen()) {
      endColdOpen();
      return;
    }
    if (event.isComposing) return;
    if (event.key === 'Escape') {
      event.preventDefault();
      event.stopPropagation();
      endColdOpen();
      hooks.cancel();
      return;
    }
    if (event.key === 'Backspace') {
      buffer = Array.from(buffer).slice(0, -1).join('');
    } else if (
      isPrintable(event.key) &&
      !event.metaKey &&
      // AltGr reports Control and Alt together and types a character.
      (!event.ctrlKey || event.altKey)
    ) {
      buffer += event.key;
    } else {
      return;
    }
    event.preventDefault();
    event.stopPropagation();
  };
  listener = onKeyDown;
  document.addEventListener('keydown', onKeyDown, true);
}

/** What was typed so far; the palette's initial query. Does not clear it. */
export function peekColdBuffer(): string {
  return buffer;
}

/** Removes the listener and forgets the buffer. */
export function endColdOpen(): void {
  if (listener) document.removeEventListener('keydown', listener, true);
  listener = null;
  buffer = '';
}

export function isColdOpenActive(): boolean {
  return listener !== null;
}
