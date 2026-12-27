import { ApiError } from '@wrapt/api-client/query';
import type { FirstInviteItem } from '@wrapt/api-client/platform';
import { missingSteps } from '@/shell/onboarding/api';
import { AuthError } from '@/shell/onboarding/public/auth-api';
import { passwordProblemMessage } from '@/shell/onboarding/public/strength';
import { writeErrorMessage } from '@/shell/states/write-error';
import { worktreesFailureText } from '../local-runner';
import { AiAccountError } from '../panel-api';
import { TeamNameError } from '../preset-defaults';
import type { CredentialAccount } from '../plan/plan';
import { AGENT_NAME, type SetupStepId } from '../plan/steps';

/** What a failed step needs from the person, besides "Try again". */
export type FailureAsk =
  | 'none'
  /** The setup code again: the setup session ran out. */
  | 'code'
  /** Another password: the server refused this one. */
  | 'password'
  /** Another email address. */
  | 'email'
  /** Another name of the person: the server refused this one. */
  | 'name'
  /** Another name of the team. */
  | 'team'
  /** Signing in: the account exists, and this browser has no session. */
  | 'sign-in'
  /** Signing in again: the write needs a sign-in from the last minutes. */
  | 'step-up'
  /** The login again: it was refused. */
  | 'credential';

/** A failure that setup explains in its own words, not with the generic sentence of its step. */
export class StepFailure extends Error {
  readonly ask: FailureAsk;
  constructor(message: string, ask: FailureAsk = 'none') {
    super(message);
    this.name = 'StepFailure';
    this.ask = ask;
  }
}

export interface FailureInfo {
  reason: string;
  ask: FailureAsk;
}

export const SESSION_OVER =
  'Your setup session ran out. Enter the setup code again; your answers are still here.';
const BAD_NAME = 'Wrapt cannot use this name. Type another one.';
const BAD_TEAM = 'Wrapt cannot use this name for your team. Type another one.';
export const SIGN_IN = 'Your account is ready. Sign in with it to go on.';

/** The names of OpenCode's keys in a sentence; the agents keep theirs. */
const ACCOUNT_NAME: Record<CredentialAccount, string> = {
  ...AGENT_NAME,
  'opencode-anthropic': 'your Anthropic API key',
  'opencode-openai': 'your OpenAI API key',
};

/** What the first invite waits for, after "this Wrapt needs" (ADR-0125 section 7). */
const INVITE_NEEDS: Partial<Record<FirstInviteItem['id'], string>> = {
  account: 'an account of yours',
  address: 'a public HTTPS address',
  signin: 'a way for people to sign in',
  ai: 'to know who pays for AI',
};

function accountFailure(error: unknown): FailureInfo {
  if (error instanceof TeamNameError) return { reason: BAD_TEAM, ask: 'team' };
  if (error instanceof AuthError) {
    if (error.serverCode === 'invalid_name') return { reason: BAD_NAME, ask: 'name' };
    switch (error.kind) {
      case 'not_local':
        return { reason: 'Wrapt cannot confirm that it runs on this Mac.', ask: 'none' };
      case 'admin_exists':
        return { reason: 'This Wrapt already has an administrator.', ask: 'none' };
      case 'network':
        return { reason: 'Wrapt could not be reached.', ask: 'none' };
      case 'invalid_password':
        return { reason: passwordProblemMessage(error.passwordCode), ask: 'password' };
      case 'invalid_email':
        return { reason: 'This is not an email address Wrapt can use.', ask: 'email' };
      default:
        return { reason: "Couldn't create your account on this Wrapt. Try again.", ask: 'none' };
    }
  }
  return { reason: writeErrorMessage(error, 'set up your Wrapt'), ask: 'none' };
}

function aiFailure(error: unknown, account: CredentialAccount): FailureInfo {
  const cause = error instanceof AiAccountError ? error.cause : error;
  if (cause instanceof ApiError && cause.kind === 'validation') {
    const reason = cause.problem?.detail ?? 'The provider did not accept that credential.';
    return { reason, ask: 'credential' };
  }
  return { reason: writeErrorMessage(cause, `connect ${ACCOUNT_NAME[account]}`), ask: 'none' };
}

function inviteFailure(error: unknown): FailureInfo {
  if (error instanceof ApiError && error.code === 'first_invite_checklist_incomplete') {
    const items = (error.problem as { items?: FirstInviteItem[] } | undefined)?.items ?? [];
    const needs = items.flatMap((item) => INVITE_NEEDS[item.id] ?? []);
    const what = needs.length > 0 ? needs.join(' and ') : 'a few more settings';
    return {
      reason: `People cannot be invited yet: this Wrapt needs ${what}. Invite them later in Admin › Users.`,
      ask: 'none',
    };
  }
  return { reason: writeErrorMessage(error, 'invite people'), ask: 'none' };
}

function finishFailure(error: unknown): FailureInfo {
  const missing = missingSteps(error);
  if (missing === undefined) {
    return { reason: writeErrorMessage(error, 'finish setup'), ask: 'none' };
  }
  const reason =
    missing.length > 0
      ? `These steps are not done yet: ${missing.join(', ')}.`
      : 'A required step is not done yet.';
  return { reason, ask: 'none' };
}

/** Why a step failed, in one sentence, and what it needs from the person. */
export function failureOf(id: SetupStepId, error: unknown): FailureInfo {
  if (error instanceof StepFailure) return { reason: error.message, ask: error.ask };
  if (error instanceof ApiError && error.kind === 'step_up_required') {
    return { reason: 'This needs a recent sign-in. Sign in again to go on.', ask: 'step-up' };
  }
  switch (id) {
    case 'account':
      return accountFailure(error);
    case 'agents':
      return { reason: worktreesFailureText(error), ask: 'none' };
    case 'payer':
      return { reason: writeErrorMessage(error, 'save who pays for AI'), ask: 'none' };
    case 'invites':
      return inviteFailure(error);
    case 'finish':
      return finishFailure(error);
    default:
      return aiFailure(error, id.slice('ai:'.length) as CredentialAccount);
  }
}
