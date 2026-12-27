import type { AiPayerChoice, PooledAcceptance } from '@wrapt/api-client/platform';

/**
 * What the mock of the first-invite checklist and who pays (OV5d, ADR-0125 section 7) remembers.
 * The address stays blocked until a test or a dev turns it on: the mock's origin is a local one,
 * and moving Wrapt to a server is OV4g's work.
 */
export interface MockFirstInviteState {
  /** `null`: `localStorage['wrapt.mock.firstInvite']` (`pending` from the visual specs), else done. */
  phase: 'pending' | 'done' | null;
  /** The public HTTPS address item is green. */
  address: boolean;
  /** A sign-in method works for other people. */
  signin: boolean;
  /** The shared runner is acknowledged. */
  runners: boolean;
  /** An active organization seat exists, so Company account can be chosen. */
  companySeat: boolean;
  /** The stored choice; `null` until an administrator chooses. */
  payer: { choice: AiPayerChoice; chosenBy: string; chosenAt: string } | null;
  /** The recorded acceptance of pooled seats. */
  acceptance: PooledAcceptance | null;
}

export function initialFirstInvite(): MockFirstInviteState {
  return {
    phase: null,
    address: false,
    signin: false,
    runners: false,
    companySeat: true,
    payer: null,
    acceptance: null,
  };
}
