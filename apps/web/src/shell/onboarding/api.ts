import { ApiError, unwrap } from '@wrapt/api-client/query';
import type { PlatformApi } from '@/data/api';
import type { OnboardingStepId, OnboardingView } from './types';

/** `GET /api/v1/onboarding`: the raw read; the query factory unwraps it. */
export const fetchOnboarding = (api: PlatformApi, signal?: AbortSignal) =>
  api.request<OnboardingView>('GET', '/api/v1/onboarding', { signal });

/** `POST /api/v1/onboarding:complete`; `409 onboarding_incomplete` throws (see `missingSteps`). */
export async function completeOnboarding(
  api: PlatformApi,
  idempotencyKey: string,
): Promise<OnboardingView> {
  return unwrap(
    await api.request<OnboardingView>('POST', '/api/v1/onboarding:complete', { idempotencyKey }),
  );
}

/** `POST /api/v1/onboarding/steps/{id}:tick`: the optional Granola step, done or undone. */
export async function tickStep(
  api: PlatformApi,
  id: OnboardingStepId,
  done: boolean,
  idempotencyKey: string,
): Promise<OnboardingView> {
  return unwrap(
    await api.request<OnboardingView>('POST', '/api/v1/onboarding/steps/{id}:tick', {
      pathParams: { id },
      body: { done },
      idempotencyKey,
    }),
  );
}

/** The step ids of a `409 onboarding_incomplete`, or `undefined` for any other error. */
export function missingSteps(error: unknown): OnboardingStepId[] | undefined {
  if (!(error instanceof ApiError) || error.code !== 'onboarding_incomplete') return undefined;
  const missing = (error.problem as { missing?: unknown } | undefined)?.missing;
  return Array.isArray(missing) ? missing.filter((id): id is string => typeof id === 'string') : [];
}
