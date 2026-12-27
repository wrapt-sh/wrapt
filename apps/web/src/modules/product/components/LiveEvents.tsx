import { cn } from '@wrapt/ui';
import { useState } from 'react';
import { Panel } from '@/shell/sdk';
import { isStoreUnavailable } from '../errors';
import { useLiveFeed } from '../live-feed';
import type { LiveEvent } from '../types';
import { Choice } from './insight-parts';
import { StoreUnavailable } from './StoreUnavailable';

const ALL = '*';

/** `13:39:27`, the mockup's `.ev .w` time; the viewer's zone. */
export const clock = (iso: string): string => {
  const d = new Date(iso);
  return Number.isNaN(d.getTime()) ? iso : d.toLocaleTimeString('en-GB');
};

/**
 * The mockup's "Live events" panel (`.stream`, PRD-07 PA-FR-39): time, event and workspace of the
 * newest events, with the "Streaming" pill, which pauses the feed. Intentional differences from
 * the mockup: an Event filter and a note when more than 20 events a second arrive (the list is a
 * sample). The workspace is named by the loaded accounts; without `dc:analytics.pii` the server
 * sends no account ids, so the column stays empty.
 */
export function LiveEvents({
  namespace,
  names,
  ready,
}: {
  namespace: string | undefined;
  /** Account key to the workspace's name. */
  names: ReadonlyMap<string, string>;
  /** False while the namespace is still being learned from the workspaces. */
  ready: boolean;
}) {
  const [paused, setPaused] = useState(false);
  const [name, setName] = useState(ALL);
  const feed = useLiveFeed({ namespace, poll: !paused, enabled: ready });
  const kinds = [...new Set(feed.events.map((e) => e.event))].sort();
  const shown = name === ALL ? feed.events : feed.events.filter((e) => e.event === name);
  return (
    <Panel
      title="Live events"
      actions={
        <span className="flex items-center gap-1.5">
          <Choice
            label="Event"
            value={kinds.includes(name) ? name : ALL}
            options={[
              { value: ALL, label: 'All events' },
              ...kinds.map((k) => ({ value: k, label: k })),
            ]}
            onChange={setName}
            className="h-6.5 w-36"
          />
          <button
            type="button"
            aria-pressed={paused}
            title={paused ? 'Resume the stream' : 'Pause the stream'}
            onClick={() => {
              setPaused((p) => !p);
            }}
            className="inline-flex h-5 cursor-pointer items-center gap-1.5 rounded-full px-2 text-[12px] text-fg shadow-[inset_0_0_0_1px_var(--line)]"
          >
            <span
              aria-hidden
              className={cn('size-1.5 rounded-full', paused ? 'bg-warn' : 'bg-good')}
            />
            {paused ? 'Paused' : 'Streaming'}
          </button>
        </span>
      }
    >
      {feed.isError && isStoreUnavailable(feed.error) ? (
        <StoreUnavailable what="Live events" />
      ) : feed.isError ? (
        <p role="alert" className="text-bad-ink">
          The live events could not be loaded.
        </p>
      ) : feed.isPending ? (
        <p role="status" className="text-fg-3">
          Loading
        </p>
      ) : shown.length === 0 ? (
        <p className="text-fg-3">No events yet</p>
      ) : (
        <ul
          aria-label="Events"
          className="m-0 flex list-none flex-col p-0 font-mono text-[11.5px] leading-[1.4]"
        >
          {shown.slice(0, 50).map((e) => (
            <Row key={e.uuid} event={e} names={names} />
          ))}
        </ul>
      )}
      {feed.sampled ? (
        <p className="mt-2 text-[12px] text-fg-3">
          More than 20 events a second arrive; the list is a sample.
        </p>
      ) : null}
    </Panel>
  );
}

function Row({ event: e, names }: { event: LiveEvent; names: ReadonlyMap<string, string> }) {
  const workspace = e.account_id ? (names.get(e.account_id) ?? '') : '';
  return (
    <li className="grid grid-cols-[62px_minmax(0,1fr)_auto] items-center gap-2.5 border-t border-line py-1.5 first:border-t-0">
      <span className="text-fg-3">{clock(e.timestamp)}</span>
      <span className="truncate text-fg">{e.event}</span>
      <span className="text-fg-3">{workspace}</span>
    </li>
  );
}
