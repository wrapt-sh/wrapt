import { formatRef, parseRef, refIdentity } from '@wrapt/api-client/refs';
import { useEffect, useRef, useState } from 'react';
import { MAX_HOPS } from '../refs/follow';
import { unavailableRef, type ResolvedRef } from '../refs/types';
import { useShellServices } from '../services';

export type ResolvedRefState =
  | { status: 'loading' }
  | { status: 'error'; retry: () => void }
  | {
      status: 'ready';
      resolved: ResolvedRef;
      /** Asks again: what is open was merged, deleted or closed to the reader in the meantime. */
      refresh: () => void;
    };

/** `@12:34` or `#u-311`: what follows the identity of a ref. */
const anchorOf = (ref: string): string => ref.slice((ref.split(/[@#]/)[0] ?? ref).length);

/** The canonical form of a ref (the router and the resolver may spell it differently). */
const canonical = (ref: string): string => {
  const parsed = parseRef(ref);
  return parsed.ok ? formatRef(parsed.value) : ref;
};

/** The canonical identity of a ref, without its anchor; chains are compared on this. */
const identityOf = (ref: string): string => {
  const parsed = parseRef(ref);
  return parsed.ok ? refIdentity(parsed.value) : (ref.split(/[@#]/)[0] ?? ref);
};

type Settled = { ref: string; attempt: number; value: ResolvedRef | Error };

/**
 * Resolves `ref` for the current caller through `shell.refs`, aborting a stale ask when the ref
 * changes. A `merged` answer (or an alias) hands the survivor to `onMoved`, which replaces
 * `peek` without a new history entry; the hops are counted like `followRef` does (at most
 * `MAX_HOPS`, never back to a ref already visited), and past that the answer is `unavailable`.
 * The hook keeps no state for a ref other than the current one, so a switch reads as loading.
 */
export function useResolvedRef(
  ref: string,
  onMoved: (canonical: string) => void,
): ResolvedRefState {
  const { refs } = useShellServices();
  const [settled, setSettled] = useState<Settled | null>(null);
  const [attempt, setAttempt] = useState(0);
  const visited = useRef<string[]>([]);
  /** The ref this hook last handed to `onMoved`; any other ref starts a new chain. */
  const expected = useRef<string | null>(null);
  const moved = useRef(onMoved);
  useEffect(() => {
    moved.current = onMoved;
  });

  useEffect(() => {
    if (canonical(ref) !== expected.current) visited.current = [];
    const controller = new AbortController();
    const settle = (value: ResolvedRef | Error) => {
      setSettled({ ref, attempt, value });
    };
    refs.resolve(ref, { signal: controller.signal }).then(
      (resolved) => {
        if (controller.signal.aborted) return;
        const isMoved =
          resolved.state === 'merged' ||
          (resolved.redirected_from !== undefined && resolved.canonical_ref !== ref);
        if (!isMoved) {
          visited.current = [];
          settle(resolved);
          return;
        }
        const next = resolved.canonical_ref;
        const nextIdentity = identityOf(next);
        if (
          visited.current.length >= MAX_HOPS ||
          [...visited.current, identityOf(ref)].includes(nextIdentity)
        ) {
          visited.current = [];
          settle(unavailableRef(ref));
          return;
        }
        visited.current = [...visited.current, identityOf(ref)];
        // The anchor of the asked ref survives the move unless the survivor carries its own.
        const target = anchorOf(next) === '' ? `${next}${anchorOf(ref)}` : next;
        expected.current = canonical(target);
        moved.current(target);
      },
      (error: unknown) => {
        if (controller.signal.aborted) return;
        // A retry starts a new chain at the current ref.
        visited.current = [];
        settle(error instanceof Error ? error : new Error('Could not resolve the reference'));
      },
    );
    return () => {
      controller.abort();
    };
  }, [refs, ref, attempt]);

  if (settled?.ref !== ref || settled.attempt !== attempt) return { status: 'loading' };
  const again = () => {
    setAttempt((n) => n + 1);
  };
  if (settled.value instanceof Error) return { status: 'error', retry: again };
  return { status: 'ready', resolved: settled.value, refresh: again };
}
