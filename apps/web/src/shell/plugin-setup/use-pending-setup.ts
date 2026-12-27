import { useRouterState } from '@tanstack/react-router';
import { useSyncExternalStore } from 'react';
import { isPluginEnabled, pluginOf, usePluginStates } from '../plugins/use-plugin-states';
import { isModuleVisible } from '../gating';
import { projectGateOf } from '../projects/current';
import { projectOf, useProjectsState } from '../projects/selectors';
import { useShellServices } from '../services';
import { pendingSetupOf, type PendingSetup } from './pending';

/**
 * The setups that ended, or were not needed, since the app started (`<project id>/<module>`). The
 * bootstrap says the same after its next read; until then, and when the record could not be
 * written, this keeps the module open.
 */
let passed: ReadonlySet<string> = new Set();
const listeners = new Set<() => void>();

const keyOf = (project: string, module: string) => `${project}/${module}`;

export function passSetup(project: string, module: string): void {
  passed = new Set([...passed, keyOf(project, module)]);
  for (const listener of [...listeners]) listener();
}

/** For tests and a new sign-in. */
export function resetPassedSetups(): void {
  passed = new Set();
  for (const listener of [...listeners]) listener();
}

const subscribe = (listener: () => void) => {
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
  };
};
const snapshot = () => passed;

/** The setup to show at the current address, or null for the module's screen. */
export function usePendingSetup(): PendingSetup | null {
  const { registry, user, features } = useShellServices();
  const location = useRouterState({ select: (s) => s.location });
  const plugins = usePluginStates();
  const projects = useProjectsState();
  const seen = useSyncExternalStore(subscribe, snapshot, snapshot);
  const segment = `/${location.pathname.split('/')[1] ?? ''}`;
  const manifest = registry.modules.find((m) => m.basePath === segment);
  if (manifest?.setup === undefined) return null;
  if (!isModuleVisible(manifest, { role: user.role, features })) return null;
  if (!isPluginEnabled(plugins, pluginOf(manifest))) return null;
  if (projectGateOf(projects, manifest.id).kind !== 'ok') return null;
  const project = projectOf(projects);
  return pendingSetupOf({
    manifest,
    project,
    role: user.role,
    pathname: location.pathname,
    search: location.search,
    passed: project !== undefined && seen.has(keyOf(project.id, manifest.id)),
  });
}
