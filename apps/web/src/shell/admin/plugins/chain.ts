import type { PluginRow } from './model';

/**
 * Pure helpers for foundation plugins: the plugins that need one, what a plugin needs switched on
 * first, and which plugins a foundation's switch-off took down. All derived from the plugin list.
 */

/** Order so that a plugin comes after the plugins of `rows` it requires; a cycle ends in list order. */
function requirementsFirst(rows: readonly PluginRow[]): PluginRow[] {
  const ids = new Set(rows.map((p) => p.id));
  const placed = new Set<string>();
  const out: PluginRow[] = [];
  let rest = [...rows];
  while (rest.length > 0) {
    const ready = rest.filter((p) => p.requires.every((r) => !ids.has(r) || placed.has(r)));
    const take = ready.length > 0 ? ready : rest;
    for (const p of take) {
      placed.add(p.id);
      out.push(p);
    }
    rest = rest.filter((p) => !take.includes(p));
  }
  return out;
}

/** Every plugin whose `requires` closure contains this one, requirements first. */
export function requiredBy(plugin: Pick<PluginRow, 'id'>, all: readonly PluginRow[]): PluginRow[] {
  const seen = new Set<string>([plugin.id]);
  const found: PluginRow[] = [];
  for (let grew = true; grew;) {
    grew = false;
    for (const p of all) {
      if (!seen.has(p.id) && p.requires.some((r) => seen.has(r))) {
        seen.add(p.id);
        found.push(p);
        grew = true;
      }
    }
  }
  return requirementsFirst(found);
}

/** The plugins that name this one as optional: they work without it and better with it. */
export function usesWhenInstalled(
  plugin: Pick<PluginRow, 'id'>,
  all: readonly PluginRow[],
): PluginRow[] {
  return all.filter((p) => p.optional?.includes(plugin.id) === true);
}

/** The enabled dependents closure: what a foundation's switch-off stops, and what `expected` carries. */
export function enabledDependents(
  plugin: Pick<PluginRow, 'id'>,
  all: readonly PluginRow[],
): PluginRow[] {
  return requiredBy(plugin, all).filter((p) => p.state === 'enabled');
}

export interface Requirements {
  /** Not-enabled plugins in the transitive `requires` closure, requirements first. */
  missing: PluginRow[];
  /** Ids the list does not hold. */
  unknown: string[];
}

/** What must be switched on first for this plugin; `missing` is what `with_requirements` carries. */
export function missingRequirements(plugin: PluginRow, all: readonly PluginRow[]): Requirements {
  const byId = new Map(all.map((p) => [p.id, p]));
  const seen = new Set<string>([plugin.id]);
  const missing: PluginRow[] = [];
  const unknown: string[] = [];
  const visit = (id: string) => {
    if (seen.has(id)) return;
    seen.add(id);
    const found = byId.get(id);
    if (!found) {
      unknown.push(id);
      return;
    }
    found.requires.forEach(visit);
    if (found.state !== 'enabled') missing.push(found);
  };
  plugin.requires.forEach(visit);
  return { missing, unknown };
}

/**
 * Whether everything the plugin needs can be switched on in the same step: a disabled plugin can,
 * and so can a foundation that was removed. A purged one, a removed plugin that is not a foundation
 * and an id the list does not hold cannot.
 */
export function canEnableTogether(
  plugin: PluginRow,
  all: readonly PluginRow[],
): { ok: boolean; blockers: string[] } {
  const { missing, unknown } = missingRequirements(plugin, all);
  const blockers = [
    ...missing
      .filter(
        (p) => !(p.state === 'disabled' || (p.state === 'maintenance' && p.foundation === true)),
      )
      .map((p) => p.id),
    ...unknown,
  ];
  return { ok: blockers.length === 0, blockers };
}

/** A plugin a foundation's switch-off took down, and the other requirements of it that are off. */
export interface RestoreCandidate {
  plugin: PluginRow;
  blockedBy: Pick<PluginRow, 'id' | 'name'>[];
}

/**
 * The plugins whose `cascade_from` is this foundation and that are still off. A requirement that is
 * itself a candidate does not block: it comes back in the same step.
 */
export function restoreCandidates(
  foundation: Pick<PluginRow, 'id'>,
  all: readonly PluginRow[],
): RestoreCandidate[] {
  const off = all.filter(
    (p) =>
      p.cascade_from === foundation.id && (p.state === 'disabled' || p.state === 'maintenance'),
  );
  const offIds = new Set(off.map((p) => p.id));
  return off.map((plugin) => ({
    plugin,
    blockedBy: plugin.requires
      .filter((id) => id !== foundation.id && !offIds.has(id))
      .flatMap((id) => {
        const found = all.find((p) => p.id === id);
        if (found?.state === 'enabled') return [];
        return [found ?? { id, name: id }];
      }),
  }));
}

/**
 * The ids `restore` carries: the ticked ones that are not blocked, and whose requirement among the
 * candidates is also coming back.
 */
export function restoreSelection(
  candidates: readonly RestoreCandidate[],
  ticked: ReadonlySet<string>,
): string[] {
  const candidateIds = new Set(candidates.map((c) => c.plugin.id));
  let ids = new Set(
    candidates
      .filter((c) => c.blockedBy.length === 0 && ticked.has(c.plugin.id))
      .map((c) => c.plugin.id),
  );
  for (let changed = true; changed;) {
    changed = false;
    for (const c of candidates) {
      if (!ids.has(c.plugin.id)) continue;
      if (c.plugin.requires.some((r) => candidateIds.has(r) && !ids.has(r))) {
        ids = new Set([...ids].filter((i) => i !== c.plugin.id));
        changed = true;
      }
    }
  }
  return candidates.filter((c) => ids.has(c.plugin.id)).map((c) => c.plugin.id);
}

/** One checkbox of the restore dialog: what it shows, and why it is locked when it is. */
export interface RestoreRow {
  plugin: PluginRow;
  /** Ticked exactly when its id is in `chosen`, so the box shows what is sent. */
  checked: boolean;
  /** The off plugins that keep it from coming back; locked while this is not empty. */
  needs: Pick<PluginRow, 'id' | 'name'>[];
}

/**
 * The effective selection and a row per candidate. A candidate whose requirement among the
 * candidates is not coming back is unchecked and needs it; its own tick stays in `ticked`, so it
 * returns when the requirement is ticked again.
 */
export function restoreRows(
  candidates: readonly RestoreCandidate[],
  ticked: ReadonlySet<string>,
): { chosen: string[]; rows: RestoreRow[] } {
  const chosen = restoreSelection(candidates, ticked);
  const chosenIds = new Set(chosen);
  const rows = candidates.map(({ plugin, blockedBy }) => {
    const needs = [...blockedBy];
    for (const id of plugin.requires) {
      const other = candidates.find((c) => c.plugin.id === id);
      if (other !== undefined && !chosenIds.has(id) && !needs.some((n) => n.id === id)) {
        needs.push({ id, name: other.plugin.name });
      }
    }
    return { plugin, checked: chosenIds.has(plugin.id), needs };
  });
  return { chosen, rows };
}
