import { Pill, cn } from '@wrapt/ui';
import {
  runnerPillText,
  runnerSlots,
  runnerStateTone,
  type RunnerStateFacts,
} from '../runner-state';

/** The state pill of a runner (mockup `rnStatePill`, member wording): "Online 2/4", "Full", "Starting, about 14 min", ... */
export function RunnerStatePill({ runner }: { runner: RunnerStateFacts }) {
  const { variant, warn } = runnerStateTone(runner.state);
  const slots = runnerSlots(runner);
  return (
    <Pill variant={variant} className={cn(warn && 'text-warn-ink')}>
      {runnerPillText(runner)}
      {slots !== null ? <span className="font-mono">{slots}</span> : null}
    </Pill>
  );
}

/** One option row of a runner list (the Continue dialog's rows build on it). */
export const OPTION =
  'flex min-h-8 w-full items-center gap-2 rounded-md px-2.5 py-1 text-left text-md outline-none hover:bg-hover focus-visible:bg-hover aria-selected:bg-accent-soft aria-disabled:cursor-not-allowed aria-disabled:opacity-55 aria-disabled:hover:bg-transparent';
