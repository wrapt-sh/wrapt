/**
 * The history rules of a peek (ADR-0026 "Peeks", SHL-FR-23), as pure decisions so they can be
 * tested without a router. `usePeek` applies them.
 *
 * - Opening with no peek open pushes an entry and marks it `peekPushed`.
 * - Opening while a peek is open (navigating inside it) replaces the entry and keeps its mark.
 * - Closing goes `history.back()` when the entry is marked; a peek that came in on a deep link has
 *   no mark and is closed by replacing the URL without `peek`.
 */

declare module '@tanstack/react-router' {
  /** Our additions to the history state of an entry (TanStack Router's `HistoryState`). */
  interface HistoryState {
    /** The shell pushed this entry to open a peek, so closing the peek can go back. */
    peekPushed?: boolean;
  }
}

export interface PeekHistoryContext {
  /** Whether the current location has `peek`. */
  open: boolean;
  /** Whether the current entry carries `peekPushed`. */
  pushed: boolean;
}

export interface OpenDecision {
  mode: 'push' | 'replace';
  /** The `peekPushed` value for the entry being written. */
  pushed: boolean;
  /** Keep the invoker recorded when the peek first opened. */
  keepInvoker: boolean;
}

export type CloseDecision = { mode: 'back' } | { mode: 'replace' } | { mode: 'none' };

export function decideOpen({ open, pushed }: PeekHistoryContext): OpenDecision {
  if (!open) return { mode: 'push', pushed: true, keepInvoker: false };
  return { mode: 'replace', pushed, keepInvoker: true };
}

export function decideClose({ open, pushed }: PeekHistoryContext): CloseDecision {
  if (!open) return { mode: 'none' };
  return pushed ? { mode: 'back' } : { mode: 'replace' };
}
