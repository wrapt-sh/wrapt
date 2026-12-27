/** Policy bootstrap (D4): `init({policy})` > `self.__hxp` > fail closed. */

import type { CollectionMode } from '@wrapt/analytics-core';

export interface Policy {
  mode: CollectionMode;
  version: number;
}

const MODES: readonly string[] = ['consent_required', 'exempt_measurement', 'full'];

export function validPolicy(p: unknown): p is Policy {
  if (typeof p !== 'object' || p === null) return false;
  const { mode, version } = p as { mode?: unknown; version?: unknown };
  return (
    typeof mode === 'string' &&
    MODES.includes(mode) &&
    Number.isInteger(version) &&
    (version as number) >= 0
  );
}

export function resolvePolicy(explicit: unknown, prefix: unknown): Policy {
  if (validPolicy(explicit)) return { mode: explicit.mode, version: explicit.version };
  if (validPolicy(prefix)) return { mode: prefix.mode, version: prefix.version };
  return { mode: 'consent_required', version: 0 };
}
