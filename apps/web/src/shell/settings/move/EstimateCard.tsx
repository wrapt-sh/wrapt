import { Button } from '@wrapt/ui';
import { WriteGate } from '@/shell/states/WriteGate';
import type { MoveChecks } from './api';
import { keyOk } from './KeysCard';
import { Fine, Panel } from './ui';

const plural = (n: number, one: string, many: string): string =>
  `${String(n)} ${n === 1 ? one : many}`;

/** 1.2 GB, 640 MB: decimal units, one decimal above a gigabyte. */
export function formatBytes(bytes: number): string {
  if (bytes >= 1e9) return `${(bytes / 1e9).toFixed(1)} GB`;
  if (bytes >= 1e6) return `${Math.round(bytes / 1e6).toString()} MB`;
  if (bytes >= 1e3) return `${Math.round(bytes / 1e3).toString()} kB`;
  return `${String(bytes)} B`;
}

/**
 * Why Move now is off, in the mockup's words ("Resolve 1 sign-in check, 1 thread and 1 key
 * first"), or null when every check passes. The server decides (`passes`); the counts only say
 * what to fix.
 */
export function blockedReason(checks: MoveChecks): string | null {
  if (checks.passes) return null;
  const people = checks.sign_in.people.filter((p) => p.way_in === 'blocked').length;
  const threads = checks.worktree.undecided;
  const keys = checks.keys.items.filter((k) => !keyOk(k)).length;
  const bits: string[] = [];
  if (people > 0) bits.push(plural(people, 'sign-in check', 'sign-in checks'));
  else if (checks.sign_in.blocks) bits.push('the sign-in check');
  if (threads > 0) bits.push(plural(threads, 'thread', 'threads'));
  if (keys > 0) bits.push(plural(keys, 'key', 'keys'));
  if (bits.length === 0) return 'Resolve the open checks first';
  const list =
    bits.length > 1
      ? `${bits.slice(0, -1).join(', ')} and ${bits[bits.length - 1] ?? ''}`
      : bits[0];
  return `Resolve ${list ?? ''} first`;
}

/** "What will pause" and "What does not move" (mockup `mvPause`). */
export function PauseCards({ checks }: { checks: MoveChecks }) {
  const { pauses } = checks;
  const queued = pauses.queued_jobs.reduce((sum, q) => sum + q.count, 0);
  const lines = [
    `${plural(pauses.running_threads, 'running thread', 'running threads')} will be suspended`,
    `${plural(pauses.active_loops, 'active Loop', 'active Loops')} will pause`,
    `${plural(queued, 'queued job', 'queued jobs')} will wait and go out from the server`,
    `${plural(pauses.connected_people, 'person is', 'people are')} signed in`,
  ];
  return (
    <>
      <Panel title="What will pause" hint="From the moment the move starts">
        <ul className="m-0 flex list-none flex-col gap-1.5 p-0 text-[13px]">
          {lines.map((line) => (
            <li key={line} className="flex items-center gap-2.5">
              <span aria-hidden="true" className="w-[22px] flex-none text-center text-fg-3">
                •
              </span>
              <span>{line}</span>
            </li>
          ))}
        </ul>
      </Panel>
      <Panel title="What does not move">
        <ul className="m-0 flex list-none flex-col gap-2 p-0 text-[13px]">
          {checks.does_not_move.map((item) => (
            <li key={item.kind} className="flex flex-col gap-0.5">
              <b className="font-medium">{notMovedTitle(item.kind)}</b>
              <span className="text-fg-2">{item.detail}</span>
            </li>
          ))}
        </ul>
      </Panel>
    </>
  );
}

const NOT_MOVED: Readonly<Partial<Record<string, string>>> = {
  clickhouse: 'ClickHouse analytics',
  file_providers: 'Sign-in set in the configuration file',
  file_settings: 'Settings in the configuration file',
  browser_sessions: 'Browser sessions',
};

const notMovedTitle = (kind: string): string => NOT_MOVED[kind] ?? kind.replaceAll('_', ' ');

/** "Estimate" with Move now (mockup `mvEstimate`). */
export function EstimateCard({
  checks,
  busy,
  onStart,
}: {
  checks: MoveChecks;
  busy: boolean;
  onStart: () => void;
}) {
  const { estimate } = checks;
  const files = estimate.total_bytes - estimate.database_bytes;
  const reason = blockedReason(checks);
  return (
    <Panel title="Estimate">
      <div className="flex flex-wrap items-center gap-3">
        <div className="flex min-w-0 flex-1 flex-col gap-0.5">
          <span className="text-md font-medium">
            Database {formatBytes(estimate.database_bytes)} · Files {formatBytes(files)}
          </span>
          <Fine>
            About {plural(estimate.downtime_minutes, 'minute', 'minutes')} of downtime. Changes are
            paused until the move finishes.
          </Fine>
          {estimate.space_unknown ? (
            <Fine>
              Wrapt cannot see how much room is left in a file storage such as S3. Check that the
              copy fits on both servers.
            </Fine>
          ) : null}
          {estimate.database_space_unknown ? (
            <Fine>
              Wrapt cannot see how much room the new server has for its database. It needs about{' '}
              {formatBytes(estimate.database_bytes)} there as well.
            </Fine>
          ) : null}
        </div>
        <WriteGate>
          {(disabled) => (
            <Button
              variant="primary"
              disabled={disabled || busy || reason !== null}
              onClick={onStart}
            >
              Move now
            </Button>
          )}
        </WriteGate>
      </div>
      {reason === null ? null : (
        <p role="status" className="m-0 text-[12.5px] text-fg-2">
          {reason}
        </p>
      )}
    </Panel>
  );
}
