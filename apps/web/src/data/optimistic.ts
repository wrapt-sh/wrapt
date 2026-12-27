/**
 * `useOptimisticPatch(ref, options)` (ADR-0021 §3, plan 4.4, D13, D19, D20, D25).
 *
 * `mutate(fields)` generates one `Idempotency-Key`, appends a pending patch to the ref's ledger
 * entry (every cached copy of the ref shows it at once) and sends the PATCH:
 *
 * - writes to one ref are **serialized** by a TanStack mutation scope, so a later write is sent
 *   only after the earlier ones (and their retries) settled;
 * - the whole send goes through the write guard (`guardedMutationFn`), so nothing is sent while
 *   offline or in read-only maintenance;
 * - the key is kept across retries (the query client retries `rate_limited`, `server` and
 *   `network` errors);
 * - on success the response is a server snapshot for the ledger; on failure the patch simply
 *   leaves the ledger and the copies are derived again; a 412's `current` is a server snapshot
 *   too. Nothing is "restored";
 * - when the ref's last pending patch settles, the entity and the collection's lists are
 *   invalidated through the read epochs, then the bridge's `settled(ref)` callback runs;
 * - after a quarantine (purge) the write is not sent if still queued, and a late answer writes
 *   nothing.
 */
import { ApiError, newIdempotencyKey, toApiError, unwrap } from '@wrapt/api-client/query';
import type { FetchResultLike } from '@wrapt/api-client/query';
import { parseQueryKey } from '@wrapt/api-client/query';
import { parseRef, refIdentity } from '@wrapt/api-client/refs';
import { useMutation } from '@tanstack/react-query';
import type { QueryScope } from '@/shell/sdk/manifest';
import { getDataLayer } from './current';
import { notify } from './notify';
import { getWriteState, guardedMutationFn, useWriteState, type WriteState } from './write-guard';

/** What the `patch` function receives next to the body. */
export interface PatchContext {
  /** The request's `Idempotency-Key` (the server echoes it as `client_key`). */
  idempotencyKey: string;
  /** `"<version>"` of the committed base; only for requests that touch a `longText` field. */
  ifMatch?: string;
  /** Never aborted today (a PATCH already sent cannot be taken back); reserved. */
  signal: AbortSignal;
}

export interface OptimisticPatchOptions<E> {
  /** The module (or `'shell'`) that owns the entity's queries. */
  module: QueryScope;
  /** The REST collection whose lists are invalidated when the writes settle. */
  collection: string;
  /** The PATCH request; resolves with the typed client's result (entity with its new `version`). */
  patch: (body: Record<string, unknown>, context: PatchContext) => Promise<FetchResultLike<E>>;
  /** Fields that are long text without a CRDT: their writes send `If-Match`. */
  longText?: readonly string[];
}

type MergePatch<T> = T extends readonly unknown[]
  ? T
  : T extends object
    ? {
        [K in keyof T]?: MergePatch<T[K]> | null;
      }
    : T;
export type PatchFields<E> = { [K in keyof E]?: MergePatch<E[K]> | null };

export interface PatchMutationOptions {
  /** Command body when it differs from the fields shown optimistically. */
  body?: Record<string, unknown>;
}

interface Vars {
  fields: Record<string, unknown>;
  body: Record<string, unknown>;
  key: string;
  patchId: number;
}

const NEVER_ABORTED = new AbortController().signal;

export interface OptimisticPatch<E> {
  mutate: (fields: PatchFields<E>, options?: PatchMutationOptions) => void;
  isPending: boolean;
  /** Whether writes are allowed right now (offline and maintenance disable them, D20). */
  writeState: WriteState;
}

export function useOptimisticPatch<E extends { readonly version: number }>(
  refInput: string,
  options: OptimisticPatchOptions<E>,
): OptimisticPatch<E> {
  const layer = getDataLayer();
  const { ledger, readEpochs } = layer;
  const parsed = parseRef(refInput);
  const ref = parsed.ok && parsed.value.type === 'key' ? refIdentity(parsed.value) : refInput;
  const writeState = useWriteState();

  /** Entity and the collection's lists: what a write to `ref` may have changed. */
  const invalidate = (): void => {
    const { module, collection } = options;
    void readEpochs.invalidate({
      predicate: (q) => {
        const k = parseQueryKey(q.queryKey);
        if (!k || k.module !== module) return false;
        return (
          (k.kind === 'entity' && k.ref === ref) ||
          (k.kind === 'list' && k.collection === collection)
        );
      },
    });
  };

  const afterSettle = (r: { live: boolean; last: boolean; stale: boolean }): void => {
    if (!r.live) return;
    if (r.last || r.stale) invalidate();
    if (r.last) ledger.notifySettled(ref);
  };

  const mutation = useMutation<E | undefined, Error, Vars>({
    scope: { id: `patch:${ref}` },
    mutationFn: guardedMutationFn(async (vars: Vars) => {
      if (!ledger.hasPatch(ref, vars.patchId)) {
        throw new ApiError({
          kind: 'forbidden',
          status: 403,
          code: 'access_revoked',
          message: `You no longer have access to ${ref}`,
        });
      }
      ledger.markSent(ref, vars.patchId);
      const { longText } = options;
      const version = ledger.baseVersion(ref);
      const needsIfMatch =
        version !== undefined &&
        longText !== undefined &&
        Object.keys(vars.fields).some((f) => longText.includes(f));
      const result = await options.patch(vars.body, {
        idempotencyKey: vars.key,
        ...(needsIfMatch ? { ifMatch: `"${String(version)}"` } : {}),
        signal: NEVER_ABORTED,
      });
      return unwrap(result);
    }),
    onSuccess: (data, vars) => {
      afterSettle(ledger.settle(ref, vars.patchId, { snapshot: data }));
    },
    onError: (error, vars) => {
      const apiError = toApiError(error);
      const current = apiError.kind === 'version_conflict' ? apiError.problem?.current : undefined;
      afterSettle(ledger.settle(ref, vars.patchId, { snapshot: current }));
      toastFailure(apiError, vars);
    },
  });

  const send = (
    fields: Record<string, unknown>,
    body: Record<string, unknown>,
    key: string,
  ): void => {
    const state = getWriteState();
    if (state.disabled) {
      notify({
        title: `Can't save ${ref}`,
        ...(state.label === null ? {} : { description: state.label }),
      });
      return;
    }
    const patchId = ledger.addPending(ref, fields, key);
    mutation.mutate({ fields, body, key, patchId });
  };

  const toastFailure = (error: ApiError, vars: Vars): void => {
    if (error.code === 'access_revoked') {
      notify({
        title: `No access to ${ref}`,
        description: 'You no longer have access to it. Your change was not sent.',
      });
    } else if (error.kind === 'version_conflict') {
      notify({
        title: `${ref} changed`,
        description: 'Someone else changed it first. Reload to see the latest version.',
        action: {
          label: 'Reload',
          onClick: () => {
            invalidate();
          },
        },
      });
    } else {
      notify({
        title: `Couldn't save ${ref}`,
        description: error.problem?.detail ?? error.message,
        action: {
          label: 'Retry',
          // The same key when the first attempt may have reached the server.
          onClick: () => {
            send(vars.fields, vars.body, error.retryable ? vars.key : newIdempotencyKey());
          },
        },
      });
    }
  };

  return {
    mutate: (fields, mutationOptions) => {
      send(fields, mutationOptions?.body ?? fields, newIdempotencyKey());
    },
    isPending: mutation.isPending,
    writeState,
  };
}
