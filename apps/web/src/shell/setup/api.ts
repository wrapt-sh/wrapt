import type { Paths } from '@wrapt/api-client/client';
import { unwrap } from '@wrapt/api-client/query';
import type { PlatformApi } from '@/data/api';
import { patchSetting, type Setting } from '@/shell/admin/system/api';

type Json<T> = T extends { content: { 'application/json': infer B } } ? B : never;

/** `GET /api/v1/admin/instance/steps`: every visible step with its state, in server order. */
export type SetupStepList = Json<Paths['/api/v1/admin/instance/steps']['get']['responses'][200]>;
export type SetupStep = SetupStepList['items'][number];
/** `GET /api/v1/admin/instance`: the name, the public origin and whether a first thread can start. */
export type InstanceView = Json<Paths['/api/v1/admin/instance']['get']['responses'][200]> & {
  /** Who finished setup, by name (OS6g-3); absent when it was not recorded. */
  completed_by?: { display_name: string } | null;
};
/** `GET /api/v1/admin/instance/checklist`: the steps still `todo`, with counts. */
export type ChecklistView = Json<
  Paths['/api/v1/admin/instance/checklist']['get']['responses'][200]
>;

/** The registered setting behind the instance name (`InstanceView.name`). */
export const INSTANCE_NAME_KEY = 'system.instance_name';

export const fetchSetupSteps = (api: PlatformApi, signal?: AbortSignal) =>
  api.request<SetupStepList>('GET', '/api/v1/admin/instance/steps', { signal });

export const fetchInstance = (api: PlatformApi, signal?: AbortSignal) =>
  api.request<InstanceView>('GET', '/api/v1/admin/instance', { signal });

export const fetchChecklist = (api: PlatformApi, signal?: AbortSignal) =>
  api.request<ChecklistView>('GET', '/api/v1/admin/instance/checklist', { signal });

/** `POST /admin/instance/steps/{id}:complete`: needs a recent sign-in (`step_up_required`). */
export async function completeSetupStep(
  api: PlatformApi,
  id: string,
  idempotencyKey: string,
): Promise<SetupStep> {
  return unwrap(
    await api.request<SetupStep>('POST', '/api/v1/admin/instance/steps/{id}:complete', {
      pathParams: { id },
      idempotencyKey,
    }),
  );
}

/**
 * `POST /admin/instance/setup:complete`: ends setup; `409 onboarding_incomplete` when a
 * required step is not done.
 */
export async function completeSetup(
  api: PlatformApi,
  idempotencyKey: string,
): Promise<InstanceView> {
  return unwrap(
    await api.request<InstanceView>('POST', '/api/v1/admin/instance/setup:complete', {
      idempotencyKey,
    }),
  );
}

/**
 * Renames the instance. There is no instance PATCH: the name is the setting
 * `system.instance_name`, written through the settings API with the version it was read at
 * (`If-Match`).
 */
export async function saveInstanceName(
  api: PlatformApi,
  name: string,
  idempotencyKey: string,
): Promise<Setting> {
  const setting = unwrap(
    await api.request<Setting>('GET', '/api/v1/admin/settings/{key}', {
      pathParams: { key: INSTANCE_NAME_KEY },
    }),
  );
  // The registered `InstanceName` value is an object, not a bare string.
  return patchSetting(api, setting, { name }, idempotencyKey);
}
