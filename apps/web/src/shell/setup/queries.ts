import type { PlatformApi } from '@/data/api';
import { auxQueryOptions, invalidateQueries } from '@/data/bound-queries';
import {
  fetchChecklist,
  fetchInstance,
  fetchSetupSteps,
  type ChecklistView,
  type InstanceView,
  type SetupStepList,
} from './api';

/**
 * Setup, Home and Admin read these again on every visit: a step's state and the first-thread readiness change
 * outside the page (the CLI, another tab), so nothing is reused as fresh.
 *
 * Keys: `['shell','aux','setup-steps']`, `['shell','aux','setup-instance']` and
 * `['shell','aux','setup-checklist']`.
 */
export const setupStepsQuery = (api: PlatformApi) => ({
  ...auxQueryOptions<SetupStepList>({
    module: 'shell',
    name: 'setup-steps',
    fetch: async (signal) => withoutPluginStep(await fetchSetupSteps(api, signal)),
  }),
  staleTime: 0,
});

/** Choosing plugins is no step of a build without plugins: setup does not ask for them there. */
function withoutPluginStep(answer: Awaited<ReturnType<typeof fetchSetupSteps>>): typeof answer {
  if (!__WRAPT_CORE__ || answer.data === undefined) return answer;
  return {
    ...answer,
    data: { ...answer.data, items: answer.data.items.filter((step) => step.id !== 'plugins') },
  };
}

export const setupInstanceQuery = (api: PlatformApi) => ({
  ...auxQueryOptions<InstanceView>({
    module: 'shell',
    name: 'setup-instance',
    fetch: (signal) => fetchInstance(api, signal),
  }),
  staleTime: 0,
});

export const setupChecklistQuery = (api: PlatformApi) => ({
  ...auxQueryOptions<ChecklistView>({
    module: 'shell',
    name: 'setup-checklist',
    fetch: (signal) => fetchChecklist(api, signal),
  }),
  staleTime: 0,
});

/** Reads the steps, the instance and the checklist again. */
export function invalidateSetup(api: PlatformApi): Promise<unknown[]> {
  return Promise.all([
    invalidateQueries({ queryKey: setupStepsQuery(api).queryKey }),
    invalidateQueries({ queryKey: setupInstanceQuery(api).queryKey }),
    invalidateQueries({ queryKey: setupChecklistQuery(api).queryKey }),
  ]);
}
