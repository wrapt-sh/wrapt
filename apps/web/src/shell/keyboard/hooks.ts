import { use, useLayoutEffect, useRef } from 'react';
import { useStore } from 'zustand';
import type { Scope, ShortcutBinding } from './registry';
import { ShortcutContext, type ShortcutRuntime, type ShortcutState } from './runtime';

export type { Scope, ShortcutBinding } from './registry';

/** The registry and store of the nearest `ShortcutProvider`. */
export function useShortcutRuntime(): ShortcutRuntime {
  const runtime = use(ShortcutContext);
  if (!runtime) throw new Error('Shortcut hooks need a ShortcutProvider');
  return runtime;
}

/** Reads the shortcut state (bindings, waiting sequence, single-key switch). */
export function useShortcutState<T>(selector: (state: ShortcutState) => T): T {
  return useStore(useShortcutRuntime().store, selector);
}

const signature = (b: ShortcutBinding): string =>
  [b.id, b.keys, b.scope, b.group, b.label, b.when ? 'when' : ''].join('\u0000');

/**
 * Registers several bindings for the life of the component. The registration follows the id,
 * keys, scope, group and label; `run` and `when` are read through a ref, so a new closure on
 * every render does not re-register.
 *
 * Everything here runs in layout effects, not passive ones: between a commit and its passive
 * effects a key press could otherwise run the previous closure, a binding whose `when` just became
 * false, or one whose host just unmounted, or slip past an overlay scope that was just mounted.
 */
export function useShortcuts(bindings: readonly ShortcutBinding[]): void {
  const { registry } = useShortcutRuntime();
  const latest = useRef(bindings);
  useLayoutEffect(() => {
    latest.current = bindings;
  });
  const key = bindings.map(signature).join('\n');
  useLayoutEffect(() => {
    const offs = latest.current.map((binding) => {
      const current = (): ShortcutBinding | undefined =>
        latest.current.find((b) => b.id === binding.id);
      return registry.register({
        ...binding,
        ...(binding.when ? { when: () => current()?.when?.() ?? false } : {}),
        run: (event) => {
          current()?.run(event);
        },
      });
    });
    return () => {
      for (const off of offs) off();
    };
    // `key` stands for the registration-relevant fields of `bindings`.
  }, [registry, key]);
}

/** Registers one binding for the life of the component. */
export function useShortcut(binding: ShortcutBinding): void {
  useShortcuts([binding]);
}

/**
 * Pushes a scope on the stack while the component is mounted (or while `active` is true). Bindings
 * of a scope run only while it is on the stack; see `registry.ts` for how scopes rank.
 */
export function useShortcutScope(scope: Scope, active = true): void {
  const { registry } = useShortcutRuntime();
  useLayoutEffect(() => {
    if (!active) return undefined;
    return registry.pushScope(scope);
  }, [registry, scope, active]);
}
