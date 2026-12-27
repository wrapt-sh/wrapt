import { toApiError } from '@wrapt/api-client/query';

/** What a failed insight write means for the edit dialog (DT6a G1, G2). */
export interface WriteProblem {
  /** Server field errors by JSON pointer (`/name`, `/query/steps`). */
  fields: Map<string, string>;
  /** Errors no field shows, and other sentences. */
  other: string[];
  /** `412`: someone changed the insight. */
  stale: boolean;
}

export const STALE_MESSAGE = 'This insight changed. Reload to see the latest version.';

export function problemOf(error: unknown): WriteProblem {
  const api = toApiError(error);
  const out: WriteProblem = { fields: new Map(), other: [], stale: false };
  if (api.kind === 'version_conflict') {
    out.stale = true;
    return out;
  }
  if (api.kind === 'validation') {
    for (const e of api.problem?.errors ?? []) {
      const text = e.message ?? e.code;
      if (e.pointer === undefined) out.other.push(text);
      else if (!out.fields.has(e.pointer)) out.fields.set(e.pointer, text);
    }
    if (out.fields.size === 0 && out.other.length === 0) out.other.push(api.message);
    return out;
  }
  out.other.push(
    api.kind === 'forbidden'
      ? 'You cannot change this insight. Save it as a new one instead.'
      : api.kind === 'offline' || api.kind === 'maintenance'
        ? api.message
        : 'The change did not go through. Try again.',
  );
  return out;
}

/**
 * Whether a read failed because the analytics store (ClickHouse) is not set up on this server or
 * cannot be reached: the server answers `503` and no retry will help (the store is a setting of
 * the server, not a hiccup).
 */
export function isStoreUnavailable(error: unknown): boolean {
  return toApiError(error).status === 503;
}

/**
 * The retry rule of Product analytics reads: the shell's (two tries for a server or network
 * error, none for a client error) except that a `503` from the analytics store is final at once,
 * so the screen can say what is missing instead of loading for seconds.
 */
export function retryUnlessStoreUnavailable(count: number, error: unknown): boolean {
  if (isStoreUnavailable(error)) return false;
  const status = toApiError(error).status;
  if (status >= 400 && status < 500 && status !== 429) return false;
  return count < 2;
}
