import type { Paths } from '@wrapt/api-client/client';
import { unwrap } from '@wrapt/api-client/query';
import type { PlatformApi } from '@/data/api';
import { auxQueryOptions } from '@/data/bound-queries';

/** `GET /api/v1/admin/onboarding/steps`: every registered step with the instance policy. */
export type OnboardingStepList =
  Paths['/api/v1/admin/onboarding/steps']['get']['responses'][200]['content']['application/json'];
export type OnboardingStepRow = OnboardingStepList['items'][number];
export type StepPolicy = OnboardingStepRow['policy'];

/** Key: `['shell','aux','admin-onboarding-steps']`. Read on screen only. */
export const onboardingStepsQuery = (api: PlatformApi) => ({
  ...auxQueryOptions<OnboardingStepList>({
    module: 'shell',
    name: 'admin-onboarding-steps',
    fetch: (signal) =>
      api.request<OnboardingStepList>('GET', '/api/v1/admin/onboarding/steps', { signal }),
  }),
  gcTime: 0,
});

/** `PATCH /api/v1/admin/onboarding/steps/{id}`: needs a recent sign-in (`step_up_required`). */
export async function setStepPolicy(
  api: PlatformApi,
  id: string,
  policy: StepPolicy,
  idempotencyKey: string,
): Promise<OnboardingStepRow> {
  return unwrap(
    await api.request<OnboardingStepRow>('PATCH', '/api/v1/admin/onboarding/steps/{id}', {
      pathParams: { id },
      body: { policy },
      idempotencyKey,
    }),
  );
}
