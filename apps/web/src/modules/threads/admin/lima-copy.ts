import type {
  LimaImageSource,
  LimaRunnerState,
  LimaSizes,
  LimaStep,
  LimaStepId,
  LimaStepState,
} from '@wrapt/api-client/platform';

/*
 * The words of the Lima VM panel and its dialog (mockup `RNL_STEPS`, `RNL_IMG`). The reasons Lima
 * cannot be set up here are not here: the server sends them as sentences, and they are shown as
 * they come.
 */

/** The six setup steps, in the words of the checklist. */
export const LIMA_STEP_LABEL: Record<LimaStepId, string> = {
  lima: 'Check Lima',
  vm: 'Create the virtual machine',
  guard: 'Limit what the VM can reach on this Mac',
  plane: 'Start the image mirror',
  image: 'Put the thread image in the VM',
  runner: 'Add the runner',
};

/** What a step shows beside its name; a running step adds how long it has run (`limaStepText`). */
export const LIMA_STEP_STATE_TEXT: Record<LimaStepState, string> = {
  todo: 'Waiting',
  running: 'Running',
  done: 'Done',
  skipped: 'Skipped',
  failed: 'Failed',
};

/** The word of the panel's header pill for each state. */
export const LIMA_STATE_TEXT: Record<LimaRunnerState, string> = {
  off: 'Off',
  setting_up: 'Setting up',
  starting: 'Starting',
  running: 'Running',
  failed: 'Failed',
  stopping: 'Stopping',
};

/** Where the thread image comes from. */
export const LIMA_IMAGE_LABEL: Record<LimaImageSource, string> = {
  source: 'Built from the source on this Mac',
  published: 'A published thread image',
  none: 'No thread image yet',
};

/** "4 CPUs · 8 GB memory · 60 GB disk". */
export function limaSizeText(sizes: LimaSizes): string {
  const cpus = `${String(sizes.cpus)} ${sizes.cpus === 1 ? 'CPU' : 'CPUs'}`;
  return `${cpus} · ${String(sizes.memory_gib)} GB memory · ${String(sizes.disk_gib)} GB disk`;
}

/**
 * A step's state as the checklist says it: "Running · 4 min" for a step that has run a minute or
 * more (whole minutes from `started_at`), "Running" alone under a minute, else the state's word.
 */
export function limaStepText(
  step: Pick<LimaStep, 'id' | 'state' | 'started_at'>,
  now: number,
): string {
  const word = LIMA_STEP_STATE_TEXT[step.state];
  if (step.state !== 'running' || step.started_at == null) return word;
  const started = Date.parse(step.started_at);
  if (Number.isNaN(started)) return word;
  const minutes = Math.floor((now - started) / 60_000);
  return minutes >= 1 ? `${word} · ${String(minutes)} min` : word;
}
