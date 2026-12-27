import { useRouter } from '@tanstack/react-router';
import type { ModuleId, TaskExtrasSpec } from './sdk/manifest';

export interface TaskExtra extends TaskExtrasSpec {
  module: ModuleId;
}

/**
 * The task sections and chips the visible modules contribute (`ModuleManifest.taskExtras`), in
 * module order. The Tasks module renders them without importing the contributing module.
 */
export function useTaskExtras(): readonly TaskExtra[] {
  const { registry, features, user } = useRouter().options.context.shell;
  return registry
    .visibleModules({ role: user.role, features })
    .flatMap((m) => (m.taskExtras ? [{ ...m.taskExtras, module: m.id }] : []));
}
