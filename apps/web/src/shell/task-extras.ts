import { useContributions } from './contributions';
import { taskExtrasPoint } from './sdk/extension-points';
import type { ModuleId, TaskExtrasSpec } from './sdk/manifest';

export interface TaskExtra extends TaskExtrasSpec {
  module: ModuleId;
}

/**
 * The task sections and chips the visible modules contribute, in module order. The Tasks module
 * renders them without importing the contributing module.
 */
export function useTaskExtras(): readonly TaskExtra[] {
  return useContributions(taskExtrasPoint).map(({ module, impl }) => ({ ...impl, module }));
}
