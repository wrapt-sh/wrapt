import { Button } from '@wrapt/ui';
import { EntityChip } from '@/shell/sdk';
import type { RunLog as RunLogState } from '../hooks/useRunLog';
import { describeLogEntry } from '../run-model';

/** `09:14:02`: the clock of an entry in the viewer's zone; the date is the run's. */
const clock = (iso: string): string => {
  const at = new Date(iso);
  return Number.isNaN(at.getTime()) ? iso : at.toLocaleTimeString('en-GB', { hour12: false });
};

/**
 * The log of a run (D12): a row per event (time, what happened in words, what it carried) with
 * *Show more* by `after_seq` when the page was full. An event kind the screen does not know shows
 * its name and JSON.
 */
export function RunLog({ log }: { log: RunLogState }) {
  if (log.status === 'pending') {
    return (
      <div
        role="status"
        aria-label="Loading the log"
        className="h-20 animate-pulse rounded-lg bg-sunken motion-reduce:animate-none"
      />
    );
  }
  if (log.status === 'error') {
    return (
      <p role="alert" className="text-sm text-fg-2">
        Could not load the log.
      </p>
    );
  }
  if (log.entries.length === 0) return <p className="text-sm text-fg-3">Nothing logged yet.</p>;
  return (
    <div className="flex flex-col gap-2.5">
      <div className="overflow-x-auto rounded-lg border border-line bg-surface">
        <table aria-label="Run log" className="w-full border-collapse text-[12.5px]">
          <thead>
            <tr className="text-left text-[11.5px] font-medium text-fg-3">
              <th className="border-b border-line px-2.5 py-1.5 whitespace-nowrap">Time</th>
              <th className="border-b border-line px-2.5 py-1.5 whitespace-nowrap">Event</th>
              <th className="border-b border-line px-2.5 py-1.5">Details</th>
            </tr>
          </thead>
          <tbody>
            {log.entries.map((entry) => {
              const line = describeLogEntry(entry);
              return (
                <tr key={entry.seq} className="align-top last:[&>td]:border-b-0">
                  <td className="border-b border-line px-2.5 py-2 whitespace-nowrap text-fg-3 tabular-nums">
                    {clock(entry.at)}
                  </td>
                  <td className="border-b border-line px-2.5 py-2 whitespace-nowrap">
                    {line.title}
                  </td>
                  <td className="border-b border-line px-2.5 py-2 break-words text-fg-2">
                    {line.detail ? (
                      <span className="whitespace-pre-wrap">{line.detail}</span>
                    ) : null}
                    {line.thread ? <EntityChip refId={line.thread} /> : null}
                  </td>
                </tr>
              );
            })}
          </tbody>
        </table>
      </div>
      {log.more ? (
        <div>
          <Button size="sm" onClick={log.showMore} disabled={log.loadingMore}>
            Show more
          </Button>
        </div>
      ) : null}
    </div>
  );
}
