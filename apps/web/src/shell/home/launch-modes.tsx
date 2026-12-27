import { useMemo, type ReactNode } from 'react';
import { ASK_MODE } from '@/shell/ask/mode';
import { useProjectModules } from '@/shell/projects/current';
import type { ModuleRegistry } from '@/shell/registry';
import type { LaunchAvailability, LaunchModeSpec, ModuleId } from '@/shell/sdk/manifest';

/*
 * The launch modes of Home's box (plan E1), shared by the box, the answer card (HL6) and "Suggested
 * for you" (E9: a card whose mode is not available is not shown): the shell's Ask, the registered
 * modes of the modules on in the project, and each mode's availability.
 */

export interface ModeEntry {
  spec: LaunchModeSpec;
  module: ModuleId;
}

/** The shell's own modes (plan E1): Ask (HL6). */
const SHELL_MODES: readonly ModeEntry[] = [{ spec: ASK_MODE, module: 'shell' }];

/**
 * The shell's modes and those of the modules on in the current project, by priority, then label
 * (plan E1).
 */
export function useLaunchModes(): readonly ModeEntry[] {
  const modules = useProjectModules();
  return useMemo(
    () =>
      [
        ...SHELL_MODES,
        ...modules.flatMap((module) =>
          (module.launch ?? []).map((spec) => ({ spec, module: module.id })),
        ),
      ].sort(
        (a, b) => a.spec.priority - b.spec.priority || a.spec.label.localeCompare(b.spec.label),
      ),
    [modules],
  );
}

/** The key that changes with the mode list: a section keys its `Availability` chain by it. */
export const modesKey = (modes: readonly ModeEntry[]): string =>
  modes.map((m) => `${m.module}.${m.spec.id}`).join(' ');

export interface Probed {
  entry: ModeEntry;
  availability: LaunchAvailability;
}

/**
 * Calls each mode's `useAvailability` once per render, one component per mode so each hook runs at
 * the top level of its own component. The parent keys the chain by the mode list (`modesKey`), so
 * a mode's hook always runs in the same component.
 */
export function Availability({
  modes,
  done,
  children,
}: {
  modes: readonly ModeEntry[];
  done: readonly Probed[];
  children: (probed: readonly Probed[]) => ReactNode;
}) {
  const [first, ...rest] = modes;
  if (!first) return children(done);
  return (
    <Probe entry={first} rest={rest} done={done}>
      {children}
    </Probe>
  );
}

function Probe({
  entry,
  rest,
  done,
  children,
}: {
  entry: ModeEntry;
  rest: readonly ModeEntry[];
  done: readonly Probed[];
  children: (probed: readonly Probed[]) => ReactNode;
}) {
  const availability = entry.spec.useAvailability();
  return (
    <Availability modes={rest} done={[...done, { entry, availability }]}>
      {children}
    </Availability>
  );
}

/** The module whose ref spec claims the prefix of `ref`, and the spec's kind. */
export function refOwner(registry: ModuleRegistry, ref: string) {
  const prefix = /^([A-Z]{1,4})-/.exec(ref)?.[1];
  if (prefix === undefined) return undefined;
  const spec = registry.refSpecFor(prefix);
  const module = registry.modules.find((m) => m.refs?.some((r) => r.prefix === prefix));
  return { kind: spec?.kind ?? null, icon: module?.icon };
}
