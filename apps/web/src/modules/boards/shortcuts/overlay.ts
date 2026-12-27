import { useCallback, useLayoutEffect, useRef } from 'react';
import { useShortcut, useShortcutScope } from '@/shell/sdk';

/**
 * Makes a dialog over the board an overlay for the keyboard (ADR-0026): while it is open the
 * board's keys (Backspace, Delete, arrows, tools) do nothing, only `mod+k` and `esc` pass, and Esc
 * closes the dialog instead of deselecting on the board.
 *
 * Returns a close function that calls `onClose` at most once per mount. Escape reaches both the
 * dialog primitive and the registry binding, so every close path (Escape, the dialog's own
 * `onOpenChange`, the buttons) goes through it.
 */
export function useBoardOverlay(name: string, onClose: () => void): () => void {
  const scope = `overlay:boards-${name}` as const;
  const closed = useRef(false);
  const latest = useRef(onClose);
  useLayoutEffect(() => {
    latest.current = onClose;
  });
  const close = useCallback(() => {
    if (closed.current) return;
    closed.current = true;
    latest.current();
  }, []);
  useShortcutScope(scope);
  useShortcut({
    id: `boards.${name}.close`,
    keys: 'esc',
    scope,
    group: 'Boards',
    label: 'Close',
    run: close,
  });
  return close;
}
