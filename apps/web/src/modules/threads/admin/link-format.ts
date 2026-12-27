import type { RunnerPairingSummary } from '@wrapt/api-client/platform';
import { clockTime } from '../format';

/** The link between Wrapt and a paired machine (OV4c): who dials, the address, the state. */
export type RunnerLink = NonNullable<RunnerPairingSummary['link']>;

/** The address Wrapt dials, or `null` when the link has none (the runner dials Wrapt). */
const addressOf = (link: RunnerLink): string | null => (link.address ? link.address : null);

/** The part after the last colon of an address: the port Wrapt dials; `null` without one. */
const portOf = (address: string | null): string | null => {
  if (address === null) return null;
  const at = address.lastIndexOf(':');
  return at < 0 || at === address.length - 1 ? null : address.slice(at + 1);
};

/**
 * The one line under the state when Wrapt and a paired machine cannot talk (mockup `rnLinkProblem`):
 * a connected link, a waiting link that Wrapt dials, and no link at all add nothing (`null`).
 */
export function linkProblem(link: RunnerLink | null | undefined): string | null {
  if (!link) return null;
  const address = addressOf(link);
  switch (link.state) {
    case 'version_refused':
      return link.update === 'wrapt'
        ? 'Update Wrapt to use this runner'
        : 'Update this runner: it uses an older connection version';
    case 'unreachable':
      return `Wrapt cannot reach ${address ?? 'the machine'}`;
    case 'key_refused':
      return link.direction === 'wrapt_dials'
        ? `Another machine answered at ${address ?? "the machine's address"}`
        : 'A machine with another key tried to connect';
    case 'unknown_to_machine':
      return 'The machine was reset: pair it again';
    case 'waiting':
      return link.direction === 'runner_dials' ? 'Waiting for the runner to connect' : null;
    case 'connected':
      return null;
  }
}

/**
 * The Link row of the drawer (mockup `rnLinkText`): since when it is connected, else the problem,
 * else "Connecting" (Wrapt dials) or "Waiting for the runner to connect".
 */
export function linkText(link: RunnerLink): string {
  if (link.state === 'connected') return `Connected since ${clockTime(link.changed_at)}`;
  return (
    linkProblem(link) ??
    (link.direction === 'wrapt_dials' ? 'Connecting' : 'Waiting for the runner to connect')
  );
}

/**
 * The drawer's warning note under the facts (mockup `drawerRunner`): the bold lead and the rest.
 * The lead is empty for the plain "Waiting for the runner to connect." `null` when there is no
 * problem to explain.
 */
export function linkNote(
  link: RunnerLink | null | undefined,
): { lead: string; rest: string } | null {
  if (linkProblem(link) === null || !link) return null;
  switch (link.state) {
    case 'version_refused':
      return link.update === 'wrapt'
        ? {
            lead: 'This runner is newer than Wrapt.',
            rest: 'Update Wrapt, then the runner connects again by itself.',
          }
        : {
            lead: 'Update this runner.',
            rest: 'Run the installer on the machine again; it connects again by itself. Its threads wait until then.',
          };
    case 'unreachable': {
      const address = addressOf(link);
      const port = portOf(address);
      return {
        lead: `Wrapt cannot reach ${address ?? 'the machine'}.`,
        rest: `Check that the machine is on and on this network${
          port === null ? '' : `, and that port ${port} is open`
        }. Wrapt keeps trying. Running threads keep running.`,
      };
    }
    case 'key_refused':
      return {
        lead: 'The machine at this address is not the one you paired.',
        rest: 'Wrapt sends it nothing. If the machine was reinstalled, pair it again and replace this runner.',
      };
    case 'unknown_to_machine':
      return {
        lead: 'The machine was reset and no longer has this pairing.',
        rest: 'Pair it again and choose this runner under “Replace an existing runner”; its threads continue there.',
      };
    default:
      return { lead: '', rest: 'Waiting for the runner to connect.' };
  }
}
