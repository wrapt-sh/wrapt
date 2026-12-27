import type { RunnerPairing, RunnerServer } from '@wrapt/api-client/platform';
import { Button, Icon } from '@wrapt/ui';
import { useQuery } from '@tanstack/react-query';
import { Info } from 'lucide-react';
import { lazy, Suspense, useState } from 'react';
import { isPendingOf } from './CloudParts';
import { runnerPairingsQuery, runnerServersQuery } from './queries';
import { providerName, shownState } from './ServerSection';
import { SERVER_POLL_MS } from './use-servers';

const Destroy = lazy(() =>
  import('./DestroyServerDialog').then((m) => ({ default: m.DestroyServerDialog })),
);
const PairDialog = lazy(() =>
  import('./PairMachineDialog').then((m) => ({ default: m.PairMachineDialog })),
);

/** What a note says about a server, and the one thing that can be done about it. */
interface Line {
  text: string;
  warn: boolean;
  /** "Destroy server" asks the provider; "Remove" closes a server that never had a machine. */
  action: 'Destroy server' | 'Remove' | null;
  /** A server up and waiting for its fingerprint check also offers "Check the fingerprint". */
  review?: boolean;
}

function lineOf(server: RunnerServer): Line | null {
  const provider = providerName(server.provider);
  // An AWS server is deleted by its person: Wrapt can only take it off the list.
  const action = server.provider === 'aws' ? 'Remove' : 'Destroy server';
  switch (shownState(server)) {
    case 'creating':
      return {
        text: `Creating ${server.name} at ${provider}. The runner appears in the list once it pairs.`,
        warn: false,
        action,
      };
    case 'running':
      // Up, and its machine has paired but the fingerprint is not checked yet: it has no runner
      // profile, so the note is where it can still be checked or destroyed. Any other pairing
      // state has nothing to say.
      return server.pairing?.state === 'pending'
        ? {
            text: `${server.name} is up at ${provider} and waiting for its fingerprint to be checked.`,
            warn: false,
            action,
            review: true,
          }
        : null;
    case 'unpaired':
      return {
        text: `${server.name} is up at ${provider}, but its runner has not paired. The setup may have failed; check the server’s console.`,
        warn: true,
        action,
      };
    case 'failed':
      return {
        text: `${server.name} was not created.${server.error ? ` ${server.error}` : ''}`,
        warn: true,
        action: 'Remove',
      };
    case 'gone':
      return {
        text: `${server.name} was deleted outside Wrapt.`,
        warn: true,
        action,
      };
    case 'destroying':
      return {
        text: `Destroying ${server.name} at ${provider}.${server.error ? ` ${server.error}` : ''}`,
        warn: false,
        // A delete that did not go through can still be finished by hand.
        action: server.error ? action : null,
      };
    default:
      return null;
  }
}

/**
 * A server Wrapt created has no runner profile until its machine pairs, so it has no row and no
 * drawer. These notes, above the Runners table, are where such a server is seen and where it can
 * be destroyed or removed. A server that is up and waiting for its fingerprint check keeps its
 * note too, with a button that opens the check. Not in the mockup, which has a runner row from
 * the start. Nothing renders when every server serves a profile (or has ended).
 */
export function UnpairedServers() {
  const servers = useQuery({
    ...runnerServersQuery(),
    // A server in motion, or waiting for its machine, is read again until it pairs or ends.
    refetchInterval: (query) =>
      query.state.data?.servers.some((s) => s.profiles.length === 0 && lineOf(s) !== null)
        ? SERVER_POLL_MS
        : false,
  });
  const [destroying, setDestroying] = useState<string | null>(null);
  const [reviewing, setReviewing] = useState<RunnerPairing | null>(null);
  const rows = (servers.data?.servers ?? []).flatMap((server) => {
    if (server.profiles.length > 0) return [];
    const line = lineOf(server);
    return line ? [{ server, line }] : [];
  });
  const waiting = rows.some(({ line }) => line.review === true);
  // The pairings are read only while a server waits for its check.
  const pairings = useQuery({ ...runnerPairingsQuery(), enabled: waiting });
  if (rows.length === 0) return null;
  return (
    <>
      {rows.map(({ server, line }) => (
        <div
          key={server.id}
          className={`mx-3.5 mb-3.5 flex items-center gap-2 rounded-[7px] px-3 py-2.25 text-[12.5px] ${line.warn ? 'bg-[color-mix(in_oklab,var(--warn)_14%,var(--surface))]' : 'bg-sunken'}`}
        >
          <Icon
            icon={Info}
            size={14}
            className={line.warn ? 'shrink-0 text-warn-ink' : 'shrink-0 text-fg-2'}
          />
          <span className="min-w-0 flex-1">{line.text}</span>
          {line.review === true ? (
            <ReviewButton
              pairing={pairings.data?.pairings.find((p) => isPendingOf(p, server.name))}
              onReview={setReviewing}
            />
          ) : null}
          {line.action ? (
            <Button
              size="sm"
              className="text-bad-ink"
              onClick={() => {
                setDestroying(server.id);
              }}
            >
              {line.action}
            </Button>
          ) : null}
        </div>
      ))}
      {reviewing ? (
        <Suspense fallback={null}>
          <PairDialog
            review={reviewing}
            onClose={() => {
              setReviewing(null);
            }}
          />
        </Suspense>
      ) : null}
      {destroying !== null ? (
        <Suspense fallback={null}>
          <Destroy
            serverId={destroying}
            onClose={() => {
              setDestroying(null);
            }}
          />
        </Suspense>
      ) : null}
    </>
  );
}

/** "Check the fingerprint", once the pending pairing of the server's runner has been read. */
function ReviewButton({
  pairing,
  onReview,
}: {
  pairing: RunnerPairing | undefined;
  onReview: (pairing: RunnerPairing) => void;
}) {
  if (!pairing) return null;
  return (
    <Button
      size="sm"
      onClick={() => {
        onReview(pairing);
      }}
    >
      Check the fingerprint
    </Button>
  );
}
