import { toApiError } from '@wrapt/api-client/query';

/** What a failed write means for a dialog (DT5a A10). */
export interface WriteProblem {
  /** Server field errors by JSON pointer (`/rules/0/value`). */
  fields: Map<string, string>;
  /** Errors whose pointer no field shows, and other sentences. */
  other: string[];
  /** `412`: someone changed the item. */
  stale: boolean;
  /** `409 in_use`: a goal still uses the virtual event. */
  inUse: boolean;
}

export const STALE_MESSAGE = 'This item changed. Reload to see the latest version.';

/** Sorts an error into the places a dialog shows it. */
export function problemOf(error: unknown): WriteProblem {
  const api = toApiError(error);
  const out: WriteProblem = { fields: new Map(), other: [], stale: false, inUse: false };
  if (api.kind === 'version_conflict') {
    out.stale = true;
    return out;
  }
  const reason = api.problem?.reason;
  if (api.kind === 'conflict' && reason === 'in_use') {
    out.inUse = true;
    return out;
  }
  if (api.kind === 'conflict' && reason === 'rebuild_in_progress') {
    out.other.push('A rebuild is already queued or running for this property.');
    return out;
  }
  if (api.kind === 'conflict' && reason === 'slug_in_use') {
    out.fields.set('/slug', 'This slug is already used in this property.');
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
  if (reason === 'agent_write_unavailable') {
    out.other.push('Agents cannot change web analytics definitions yet.');
    return out;
  }
  if (api.kind === 'forbidden') {
    out.other.push('You cannot change web analytics definitions.');
    return out;
  }
  out.other.push(
    api.kind === 'offline' || api.kind === 'maintenance'
      ? api.message
      : 'The change did not go through. Try again.',
  );
  return out;
}

/** The first error among these pointers. */
export const firstError = (
  fields: ReadonlyMap<string, string>,
  ...pointers: string[]
): string | undefined => pointers.map((p) => fields.get(p)).find((m) => m !== undefined);

/** Errors under `prefix` (`/rules/0`): the row's. */
export function rowError(fields: ReadonlyMap<string, string>, prefix: string): string | undefined {
  for (const [pointer, text] of fields)
    if (pointer === prefix || pointer.startsWith(`${prefix}/`)) return text;
  return undefined;
}
