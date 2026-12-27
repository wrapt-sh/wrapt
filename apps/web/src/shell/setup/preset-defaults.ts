import { ApiError, newIdempotencyKey, unwrap } from '@wrapt/api-client/query';
import type { PlatformApi } from '@/data/api';
import { completeSetupStep, saveInstanceName } from './api';
import { applyPreset, fetchPresets, fetchSignup, patchSignup, type SignupMode } from './panel-api';

/** The server refused the team's name itself, so only another name helps. */
export class TeamNameError extends Error {
  constructor(cause: ApiError) {
    super('The team name was refused', { cause });
    this.name = 'TeamNameError';
  }
}

const SIGNUP_MODES: readonly string[] = ['invite', 'domain', 'approval', 'closed'];

/**
 * ADR-0123 section 3: the use chooses a preset, and the server only records it. This writes its
 * defaults, while `InstanceView.preset_applied` is false. The order makes a failure resumable:
 *
 * 1. `PATCH /admin/signup` to the preset's `sign_up` mode (`GET /admin/instance/presets`), when it
 *    differs from the current mode;
 * 2. the team's name, when there is one, as the setting `system.instance_name`; then
 *    `POST /admin/instance/steps/instance:complete`;
 * 3. `POST /admin/instance/presets/{id}:apply`, last: the plugin set, and the server then sets
 *    `preset_applied`, which is what keeps this from running again.
 *
 * The first failure stops the run and is thrown. Every step is idempotent and the stamp comes
 * last, so a retry or a reload resumes where it stopped.
 */
export async function writePresetDefaults(
  api: PlatformApi,
  preset: string,
  team: string | null,
): Promise<void> {
  const presets = unwrap(await fetchPresets(api));
  const intended = presets.items.find((p) => p.id === preset)?.sign_up;
  if (intended !== undefined && SIGNUP_MODES.includes(intended)) {
    const policy = unwrap(await fetchSignup(api));
    if (policy.mode !== intended) {
      await patchSignup(api, policy, { mode: intended as SignupMode }, newIdempotencyKey());
    }
  }
  if (team !== null) {
    try {
      await saveInstanceName(api, team, newIdempotencyKey());
    } catch (error) {
      if (error instanceof ApiError && error.kind === 'validation') throw new TeamNameError(error);
      throw error;
    }
  }
  await completeSetupStep(api, 'instance', newIdempotencyKey());
  await applyPreset(api, preset, newIdempotencyKey());
}
