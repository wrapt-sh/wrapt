/**
 * Query keys (ADR-0021 §1, plan D3 and D23).
 *
 * Every key starts with a scope: a module id, or `'shell'` for the shell's own data. The
 * realtime bridge maps keys to ADR-0005 topics from these shapes, and the persistence allow-list
 * matches on them, so nothing builds a key by hand.
 */

/** A module id or `'shell'`. */
export type QueryScope = string;

/** `[scope, 'entity', ref]`. */
export type EntityKey = readonly [scope: QueryScope, 'entity', ref: string];
/** `[scope, 'list', collection]` or `[scope, 'list', collection, params]`. */
export type ListKey =
  | readonly [scope: QueryScope, 'list', collection: string]
  | readonly [scope: QueryScope, 'list', collection: string, params: unknown];
/** `[scope, 'aux', name]` or `[scope, 'aux', name, params]`. */
export type AuxKey =
  | readonly [scope: QueryScope, 'aux', name: string]
  | readonly [scope: QueryScope, 'aux', name: string, params: unknown];

/** The key of one entity. */
export function entityKey(scope: QueryScope, ref: string): EntityKey {
  return [scope, 'entity', ref];
}

/** The key of a list of one REST collection; `params` is omitted from the key when undefined. */
export function listKey(scope: QueryScope, collection: string, params?: unknown): ListKey {
  return params === undefined ? [scope, 'list', collection] : [scope, 'list', collection, params];
}

/** The key of auxiliary data (counters, backlinks, inbox, …). */
export function auxKey(scope: QueryScope, name: string, params?: unknown): AuxKey {
  return params === undefined ? [scope, 'aux', name] : [scope, 'aux', name, params];
}

/** A key read back. */
export type ParsedQueryKey =
  | { kind: 'entity'; module: QueryScope; ref: string }
  | { kind: 'list'; module: QueryScope; collection: string; params?: unknown }
  | { kind: 'aux'; module: QueryScope; name: string; params?: unknown };

/** Reads a key built by the helpers; `undefined` for any other key (analytics, foreign). */
export function parseQueryKey(key: readonly unknown[]): ParsedQueryKey | undefined {
  const [scope, kind, third] = key;
  if (typeof scope !== 'string' || typeof third !== 'string') return undefined;
  if (kind === 'entity') {
    return key.length === 3 ? { kind, module: scope, ref: third } : undefined;
  }
  if (kind === 'list' && key.length <= 4) {
    return key.length === 4
      ? { kind, module: scope, collection: third, params: key[3] }
      : { kind, module: scope, collection: third };
  }
  if (kind === 'aux' && key.length <= 4) {
    return key.length === 4
      ? { kind, module: scope, name: third, params: key[3] }
      : { kind, module: scope, name: third };
  }
  return undefined;
}
