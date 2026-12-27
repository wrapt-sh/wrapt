import { useSyncExternalStore } from 'react';

/**
 * What a moved or receiving Wrapt answers to every request (OV4f): `410 moved` on the computer
 * Wrapt left, with the new address in the problem's `moved_to`; `503` with `reason: "receiving"`
 * on the server that holds a move it has not switched to yet. A leaf module (no React tree, no
 * page imports): boot and the sign-in pages read it while the pages themselves load on demand.
 */
export interface MovedFacts {
  movedTo: string | undefined;
  /** When the copy on this computer is deleted (RFC 3339); absent from an older server. */
  fallbackDeleteAt: string | undefined;
  /** Whether the new server confirmed the move; absent from an older server. */
  commitAcked: boolean | undefined;
}

export type MoveRefusal = ({ kind: 'moved' } & MovedFacts) | { kind: 'receiving' };

function field(body: unknown, name: string): unknown {
  return typeof body === 'object' && body !== null
    ? (body as Record<string, unknown>)[name]
    : undefined;
}

/** The refusal a response is, or `undefined` for any other answer. */
export function moveRefusalOf(status: number, body: unknown): MoveRefusal | undefined {
  if (status === 410 && field(body, 'code') === 'moved') {
    const to = field(body, 'moved_to');
    const at = field(body, 'fallback_delete_at');
    const acked = field(body, 'commit_acked');
    return {
      kind: 'moved',
      movedTo: typeof to === 'string' ? to : undefined,
      fallbackDeleteAt: typeof at === 'string' ? at : undefined,
      commitAcked: typeof acked === 'boolean' ? acked : undefined,
    };
  }
  if (status === 503 && field(body, 'reason') === 'receiving') return { kind: 'receiving' };
  return undefined;
}

let current: MoveRefusal | undefined;
const listeners = new Set<() => void>();

/** A page that makes its own requests (the sign-in pages) reports a refusal it saw. */
export function reportMoveRefusal(status: number, body: unknown): void {
  const refusal = moveRefusalOf(status, body);
  if (refusal === undefined) return;
  current = refusal;
  for (const listener of [...listeners]) listener();
}

/** Forgets a reported refusal (tests). */
export function clearMoveRefusal(): void {
  current = undefined;
  for (const listener of [...listeners]) listener();
}

/** The refusal a request of this page met, if any. */
export function useMoveRefusal(): MoveRefusal | undefined {
  return useSyncExternalStore(
    (listener) => {
      listeners.add(listener);
      return () => {
        listeners.delete(listener);
      };
    },
    () => current,
  );
}

/** `http` and `https` addresses only: the page links to this, so no `javascript:` or other scheme. */
export function safeOrigin(value: string | undefined): string | undefined {
  if (value === undefined) return undefined;
  try {
    const url = new URL(value);
    return url.protocol === 'https:' || url.protocol === 'http:' ? url.origin : undefined;
  } catch {
    return undefined;
  }
}
