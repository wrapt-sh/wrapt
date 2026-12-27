import type { RunnerServer } from '@wrapt/api-client/platform';
import { Button, Icon } from '@wrapt/ui';
import { useQuery } from '@tanstack/react-query';
import { Info } from 'lucide-react';
import { lazy, Suspense, useState, type KeyboardEvent } from 'react';
import { burstUse, costShort, isLiveBurst, usageText, whenText } from './burst-format';
import { AdminPanel, TH } from './Frame';
import { runnerServersQuery } from './queries';
import { providerName, ServerPill } from './ServerSection';
import { burstListInterval } from './use-servers';

const Destroy = lazy(() =>
  import('./DestroyServerDialog').then((m) => ({ default: m.DestroyServerDialog })),
);

/** Remove is offered unless the server is being removed and nothing went wrong (the dialog then has nothing to add). */
const canRemove = (server: RunnerServer): boolean =>
  server.state === 'destroying' ? Boolean(server.error) : true;

/**
 * The "Temporary runners" strip above the runners table (OV5c; mockup `buStrip`): one row for
 * each temporary cloud runner that is still there, with its state, whether it is busy or how long
 * it has been idle, what it has cost so far, and Remove. Nothing renders when there is none, so
 * an install that never starts one sees no change. While one is shown the list is read again
 * (every 30 seconds, sooner while one is coming up or going down), and the times come from the
 * server's own clock.
 */
export function TemporaryRunners({ onOpenRunner }: { onOpenRunner: (name: string) => void }) {
  const servers = useQuery({
    ...runnerServersQuery(),
    refetchInterval: (query) => burstListInterval(query.state.data?.servers),
  });
  const [removing, setRemoving] = useState<string | null>(null);
  const rows = (servers.data?.servers ?? []).filter(isLiveBurst);
  if (rows.length === 0) return null;
  return (
    <div className="mb-3">
      <AdminPanel
        title="Temporary runners"
        aside={<span className="text-sm text-fg-2">{`${String(rows.length)} running`}</span>}
      >
        <div className="overflow-x-auto px-3.5 pb-3">
          <table className="w-full border-collapse text-md">
            <thead>
              <tr className="border-b border-line text-left text-[11.5px] text-fg-2">
                <th className={TH}>Runner</th>
                <th className={TH}>Server</th>
                <th className={TH}>State</th>
                <th className={TH}>Use</th>
                <th className={TH}>Cost</th>
                <th className={TH}>
                  <span className="sr-only">Remove</span>
                </th>
              </tr>
            </thead>
            <tbody>
              {rows.map((server) => (
                <Row
                  key={server.id}
                  server={server}
                  onOpen={onOpenRunner}
                  onRemove={() => {
                    setRemoving(server.id);
                  }}
                />
              ))}
            </tbody>
          </table>
        </div>
        <div className="mx-3.5 mb-3.5 flex items-start gap-2 rounded-[7px] bg-sunken px-3 py-2.25 text-[12.5px]">
          <Icon icon={Info} size={14} className="mt-px shrink-0 text-fg-2" />
          <span>
            Wrapt starts and removes nothing on its own. The cost is an estimate from the provider’s
            listed price; Wrapt never charges it.
          </span>
        </div>
      </AdminPanel>
      {removing !== null ? (
        <Suspense fallback={null}>
          <Destroy
            serverId={removing}
            onClose={() => {
              setRemoving(null);
            }}
          />
        </Suspense>
      ) : null}
    </div>
  );
}

function Row({
  server,
  onOpen,
  onRemove,
}: {
  server: RunnerServer;
  onOpen: (name: string) => void;
  onRemove: () => void;
}) {
  const runner = server.profiles[0];
  const busy = burstUse(server).kind === 'busy';
  return (
    <tr
      className={`border-b border-line align-middle last:border-b-0${runner === undefined ? '' : ' cursor-pointer hover:bg-hover'}`}
      {...(runner === undefined
        ? {}
        : {
            tabIndex: 0,
            'aria-label': `${runner}, temporary runner`,
            onClick: () => {
              onOpen(runner);
            },
            onKeyDown: (event: KeyboardEvent<HTMLTableRowElement>) => {
              if (
                event.target === event.currentTarget &&
                (event.key === 'Enter' || event.key === ' ')
              ) {
                event.preventDefault();
                onOpen(runner);
              }
            },
          })}
    >
      <td className="px-2.5 py-2 font-mono font-medium">{server.name}</td>
      <td className="px-2.5 py-2">
        <div>
          {providerName(server.provider)} · <span className="font-mono">{server.size}</span>
        </div>
        <div className="text-[11.5px] text-fg-2">
          {`${server.region} · started ${whenText(server.created_at)}`}
        </div>
      </td>
      <td className="px-2.5 py-2">
        <ServerPill server={server} />
      </td>
      <td className="px-2.5 py-2">{busy ? <b>{usageText(server)}</b> : usageText(server)}</td>
      <td className="px-2.5 py-2">{costShort(server)}</td>
      <td className="px-2.5 py-2 text-right">
        {canRemove(server) ? (
          <Button
            size="sm"
            className="text-bad-ink"
            aria-label={`Remove ${server.name}`}
            onClick={(event) => {
              event.stopPropagation();
              onRemove();
            }}
          >
            Remove
          </Button>
        ) : null}
      </td>
    </tr>
  );
}
