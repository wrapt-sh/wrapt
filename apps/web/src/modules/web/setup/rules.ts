import type { WebProperty } from '../types';

/** When visits are measured, as the setup asks it, and the consent policies behind the answers. */

export type Policy = Pick<WebProperty['consent_policy'], 'default_mode' | 'modes'>;
export type RulesAnswer = 'region' | 'all' | 'own';

/** The policy every new site has (ADR-0068): asked first where it is required. */
export const BY_REGION: Policy = {
  default_mode: 'full',
  modes: {
    CH: 'consent_required',
    EEA: 'consent_required',
    FR: 'exempt_measurement',
    UK: 'consent_required',
  },
};

export const ASK_ALL: Policy = { default_mode: 'consent_required', modes: {} };

/** Which answer a policy stands for. */
export function answerOf(policy: Policy): RulesAnswer {
  const used = [policy.default_mode, ...Object.values(policy.modes)];
  if (used.every((mode) => mode === 'consent_required')) return 'all';
  const regions = Object.keys(BY_REGION.modes);
  const same =
    policy.default_mode === BY_REGION.default_mode &&
    Object.keys(policy.modes).length === regions.length &&
    regions.every((region) => policy.modes[region] === BY_REGION.modes[region]);
  return same ? 'region' : 'own';
}
