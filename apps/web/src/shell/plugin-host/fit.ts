import { createModuleRegistry, validateNavigation } from '../registry';
import { refusalText, type ModuleContribution } from '../sdk/extension-points';
import type { ModuleManifest } from '../sdk/manifest';
import type { PluginWithScreens, RefusedContribution } from './installed';

/** A plugin and the modules it would add to the app. */
export interface Candidate {
  plugin: PluginWithScreens;
  modules: readonly ModuleManifest[];
}

/**
 * Those of `found` that the app can take together with its `own` modules, in the order of `found`,
 * and why it cannot take the others.
 *
 * Of two that claim the same, the first stays. A tab needs the module that it belongs to, wherever
 * that one is in the list. Without it the plugin of the tab is left out, and what it claimed is free
 * for the others.
 */
export function fitTogether<T extends Candidate>(
  own: readonly ModuleManifest[],
  found: readonly T[],
): { kept: T[]; errors: ReadonlyMap<T, unknown> } {
  const errors = new Map<T, unknown>();
  const passes = (one: T, check: () => void): boolean => {
    try {
      check();
      errors.delete(one);
      return true;
    } catch (error) {
      errors.set(one, error);
      return false;
    }
  };
  const modulesWith = (kept: readonly T[]) => [...own, ...kept.flatMap((one) => one.modules)];
  const claims = (list: readonly T[]) => {
    const kept: T[] = [];
    for (const one of list) {
      if (passes(one, () => createModuleRegistry(modulesWith([...kept, one]), 'later'))) {
        kept.push(one);
      }
    }
    return kept;
  };
  const withoutParent = (kept: readonly T[]) => {
    const all = modulesWith(kept);
    const check = (one: T) => () => {
      for (const module of one.modules) validateNavigation(module, all);
    };
    return kept.filter((one) => !passes(one, check(one)));
  };

  const lost = new Set<T>();
  let kept = claims(found);
  for (let more = withoutParent(kept); more.length > 0; more = withoutParent(kept)) {
    for (const one of more) lost.add(one);
    kept = claims(found.filter((one) => !lost.has(one)));
  }
  // The parent of one may have been pushed out by another of them, and is here now.
  for (const one of lost) {
    if (passes(one, () => createModuleRegistry(modulesWith([...kept, one])))) kept.push(one);
  }
  return { kept: found.filter((one) => kept.includes(one)), errors };
}

/**
 * An extension point for one takes the first contribution, those of the app's `own` modules before
 * the plugins'. A later one is left out of its module and named; the rest of its plugin stays.
 */
export function onePerPoint(
  own: readonly ModuleManifest[],
  found: readonly Candidate[],
): { modules: ModuleManifest[]; refused: ReadonlyMap<string, readonly RefusedContribution[]> } {
  const keyOf = ({ point, version }: ModuleContribution) => `${point}@${version}`;
  // Each contributor repeats the declaration of the point: one that says `single` is enough.
  const single = new Set(
    [...own, ...found.flatMap((one) => one.modules)]
      .flatMap((module) => module.contributes ?? [])
      .filter((contribution) => contribution.slot === 'single')
      .map(keyOf),
  );
  const holders = new Map<string, string>();
  const refused = new Map<string, RefusedContribution[]>();
  /** The name of who has the place; undefined when `name` has it now or the point is for many. */
  const holderBefore = (contribution: ModuleContribution, name: string): string | undefined => {
    const key = keyOf(contribution);
    const holder = holders.get(key);
    if (holder === undefined && single.has(key)) holders.set(key, name);
    return holder;
  };
  for (const module of own) {
    for (const contribution of module.contributes ?? []) holderBefore(contribution, module.label);
  }
  const modules = found.flatMap(({ plugin, modules: ones }) =>
    ones.map((module) => {
      if (!module.contributes) return module;
      const contributes = module.contributes.filter((contribution) => {
        const { point } = contribution;
        const holder = holderBefore(contribution, plugin.name);
        if (holder === undefined) return true;
        refused.set(plugin.id, [...(refused.get(plugin.id) ?? []), { point, holder }]);
        console.error(refusalText(point, holder, plugin.name));
        return false;
      });
      return { ...module, contributes };
    }),
  );
  return { modules, refused };
}
