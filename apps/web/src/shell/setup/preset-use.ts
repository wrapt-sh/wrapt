import type { Use } from './plan/plan';

const USES: ReadonlyMap<string, Use> = new Map<string, Use>([
  ['local', 'solo'],
  ['personal', 'always'],
  ['company', 'team'],
]);

/** The use behind the preset the server recorded; `null` when it recorded none, or a newer one. */
export const presetUse = (preset: string | null | undefined): Use | null =>
  USES.get(preset ?? '') ?? null;
