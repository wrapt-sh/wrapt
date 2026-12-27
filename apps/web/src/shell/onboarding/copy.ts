import type { OnboardingStep } from './types';

/**
 * The checklist's copy, keyed by the server's step id (mockup `obChecklist`). A step the server
 * lists that has no entry here is drawn from the server's own title, description, `kind` and
 * `provider` (OS6e). The step id is not always the provider id: the `github` step connects the
 * provider `github_user`.
 */
export interface StepCopy {
  /** The provider's name in messages ("Google did not ..."). */
  provider?: string;
  description: string;
  /** Permission tags under the description. */
  scopes?: readonly string[];
  /** A small line under the tags. */
  note?: string;
  /** The primary action's label, and its label when the connection needs reconnect. */
  action?: { label: string; reconnect?: string };
  /** Shown under the action when it is available. */
  hint?: string;
  /** The id of a step that must be settled first (the step waits while that step is required). */
  waitsFor?: string;
  /** The step is optional (a tag; without `connects`, the Done button instead of a connect action). */
  optional?: boolean;
  /**
   * The provider id the step connects when it differs from the step id. An optional step with a
   * provider is a connection step: its button starts the connection and never ticks.
   */
  connects?: string;
  /**
   * The step turns on a feature of the person's Google connection (`email`, ADR-0110): its button
   * starts the Google consent again with these features, and the return lands on `/welcome`.
   */
  features?: readonly string[];
  /** The pill of a connected step, instead of "Connected as <account>". */
  connectedLabel?: string;
}

export const STEP_COPY: Readonly<Record<string, StepCopy>> = {
  google: {
    provider: 'Google',
    description:
      'Wrapt uses your calendar to find meetings and Google Meet recordings in Drive to transcribe them.',
    scopes: ['Calendar: read events', 'Meet recordings: read in Drive'],
    note: 'Wrapt never reads your email.',
    action: { label: 'Connect Google', reconnect: 'Reconnect Google' },
  },
  email: {
    provider: 'Google',
    description:
      'Write to customers and partners from Wrapt, sent from your own address. Wrapt only asks to send email you write. It never reads your mail.',
    action: { label: 'Enable email', reconnect: 'Reconnect Google' },
    hint: 'You can turn it on later in Settings, My connections.',
    waitsFor: 'google',
    optional: true,
    features: ['email'],
    connectedLabel: 'Enabled',
  },
  granola: {
    description:
      "In Granola, add your meeting notes to the company's Wrapt folder. Then Wrapt can read them with your other recordings.",
    optional: true,
  },
  github: {
    provider: 'GitHub',
    connects: 'github_user',
    description:
      'Wrapt uses your GitHub account only to show your name on your pull requests and commits, and keeps no GitHub access token.',
    action: { label: 'Connect GitHub', reconnect: 'Reconnect GitHub' },
    optional: true,
  },
};

/**
 * The provider a step connects: the copy's `connects`, else the server's `provider`, else the step
 * id (`github` is `github_user`).
 */
export const providerOfStep = (step: Pick<OnboardingStep, 'id' | 'provider'>): string =>
  STEP_COPY[step.id]?.connects ?? step.provider ?? step.id;

/**
 * The step an OAuth return belongs to: the step whose copy connects the provider, else a step the
 * server lists without copy that connects it, else the provider id.
 */
export const stepOfProvider = (
  providerId: string,
  steps: readonly Pick<OnboardingStep, 'id' | 'provider'>[] = [],
): string =>
  Object.entries(STEP_COPY).find(([, copy]) => copy.connects === providerId)?.[0] ??
  steps.find((s) => !(s.id in STEP_COPY) && s.provider === providerId)?.id ??
  providerId;

export const CHECKLIST_COPY = {
  title: 'Set up Wrapt',
  continue: 'Continue to Wrapt',
  continueFine: 'Continue unlocks when the required steps are done.',
  granolaDone: 'Done',
  granolaUndo: 'Done, undo',
  optional: 'Optional',
  skip: 'Skip',
  skipped: 'Skipped',
} as const;

/** "n of m required steps done". */
export const progressLabel = (done: number, total: number) =>
  `${String(done)} of ${String(total)} required steps done`;

/** The checklist's intro line, from the number of required steps. */
export const introLabel = (total: number): string => {
  if (total <= 0) return 'Nothing to set up. You can connect accounts later in Settings.';
  if (total === 1) return 'One quick step, once. You can change it later in Settings.';
  const count = total === 2 ? 'Two' : String(total);
  return `${count} quick steps, once. You can change them later in Settings.`;
};

/** "Connect <name> first." under a step that waits for another. */
export const waitFirstLabel = (name: string): string => `Connect ${name} first.`;

/**
 * The invite dialog's note for a member: the providers of the required steps ("connect Google and
 * GitHub"), else the generic "finish the required setup steps".
 */
export const inviteMemberNote = (
  steps: readonly (StepView & Pick<OnboardingStep, 'provider' | 'required'>)[],
): string => {
  const names = [
    ...new Set(steps.filter((s) => s.required && s.provider).map((s) => stepProviderName(s))),
  ];
  const last = names.pop();
  const action =
    last === undefined
      ? 'finish the required setup steps'
      : `connect ${names.length === 0 ? last : `${names.join(', ')} and ${last}`}`;
  return `Members must use a Workspace account and ${action} after signing in.`;
};

/** The step fields the copy falls back to when the step has no entry in `STEP_COPY`. */
type StepView = Pick<
  OnboardingStep,
  'id' | 'title' | 'provider_name' | 'action_label' | 'hint' | 'waits_for' | 'icon'
>;

/** The provider's name in messages: the copy's, else the server's `provider_name`, else the title. */
export const stepProviderName = (step: StepView): string =>
  STEP_COPY[step.id]?.provider ?? step.provider_name ?? step.title;

/** The step this step waits for: the copy's `waitsFor`, else the server's `waits_for`. */
export const stepWaitsFor = (step: StepView): string | undefined =>
  STEP_COPY[step.id]?.waitsFor ?? step.waits_for ?? undefined;

/** The hint under the action: the copy's, else the server's. */
export const stepHint = (step: StepView): string | undefined =>
  STEP_COPY[step.id]?.hint ?? step.hint ?? undefined;

/** The primary action's labels for a step without copy: the server's label, else Connect. */
export const stepActionLabels = (step: StepView): { label: string; reconnect: string } => ({
  label: step.action_label ?? 'Connect',
  reconnect: 'Reconnect',
});
