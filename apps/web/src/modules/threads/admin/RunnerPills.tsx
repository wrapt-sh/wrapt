import type { RunnerPairing, RunnerProfile } from '@wrapt/api-client/platform';
import { Pill } from '@wrapt/ui';
import { runnerPillText, runnerSlots, runnerStateTone } from '../runner-state';
import { egressLabel, profileState } from './runner-format';
import { isWaiting } from './use-pairings';

/**
 * The one state pill (OV4e, mockup `rnStatePill`): Online with its slots ("2/4"), Full, Offline,
 * "Starting, about 14 min", Never connected, Disabled, Draining or Unpaired. Administrators read "Disabled"; the words and
 * the tones are the shared ones of `runner-state.ts`.
 */
export function StatePill({ runner }: { runner: RunnerProfile }) {
  const state = profileState(runner);
  const tone = runnerStateTone(state);
  const slots = runnerSlots({
    state,
    running: runner.running,
    max_running: runner.max_running,
  });
  return (
    <Pill variant={tone.variant} className={tone.warn ? 'text-warn-ink' : ''}>
      {runnerPillText({ state, starting_until: runner.starting_until }, 'admin')}
      {slots ? (
        <>
          {' '}
          <span className="font-mono">{slots}</span>
        </>
      ) : null}
    </Pill>
  );
}

/**
 * The state pill, or "Waiting for confirmation" for a new machine whose fingerprint nobody has
 * confirmed yet (OV4b, mockup `rnPill`); in the list, "New controller waiting" next to a runner
 * another machine is pairing to replace, and "Needs acknowledgement" next to an enabled runner
 * whose shared backend nobody has acknowledged (mockup: not for a disabled or unpaired one).
 */
export function StatusPill({
  runner,
  showAcknowledgement,
  pairing,
}: {
  runner: RunnerProfile;
  showAcknowledgement: boolean;
  /** The runner's full pairing, once the list has it (OV4b). */
  pairing?: RunnerPairing | undefined;
}) {
  // A new machine waits for its fingerprint (mockup `rnPill`); a machine replacing the controller
  // of a runner leaves the runner as it is and is flagged in the list only.
  const waiting = isWaiting(pairing);
  return (
    <span className="inline-flex flex-wrap items-center gap-1.5">
      {waiting ? (
        <Pill variant="idle" className="text-warn-ink">
          Waiting for confirmation
        </Pill>
      ) : (
        <StatePill runner={runner} />
      )}
      {showAcknowledgement && pairing?.state === 'pending' && pairing.adopting ? (
        <Pill variant="idle" className="text-warn-ink">
          New controller waiting
        </Pill>
      ) : null}
      {showAcknowledgement && runner.enabled && runner.acknowledgement_missing ? (
        <Pill variant="idle" className="text-warn-ink">
          Needs acknowledgement
        </Pill>
      ) : null}
    </span>
  );
}

/** The egress badge (mockup `.rn-egress`): an open egress is the one to notice. */
export function EgressTag({ badge }: { badge: string }) {
  return (
    <Pill variant="neutral" className={badge === 'open' ? 'text-warn-ink' : ''}>
      {egressLabel(badge)}
    </Pill>
  );
}
