import { Drawer, DrawerBody, DrawerContent, DrawerHeader, DrawerTitle } from '@wrapt/ui';
import { useQuery } from '@tanstack/react-query';
import { useState } from 'react';
import { auxQueryOptions, moduleRequest } from '@/shell/sdk';
import { LIVE_REFRESH_MS } from '../api';
import type { Live, LiveEvent } from '../types';
import { CountryNote } from './CountrySource';
import { Choice, TD, TH } from './parts';

/** The most events the drawer keeps. */
export const LIVE_CAP = 200;
const ALL = '*';

interface Feed {
  events: LiveEvent[];
  cursor: string | null;
}

const clock = (iso: string): string => {
  const d = new Date(iso);
  return Number.isNaN(d.getTime()) ? iso : d.toLocaleTimeString('en-GB');
};

/**
 * The live event stream (WEB-FR-54): `GET .../live` newest first, polled every 10 s with the last
 * cursor; new events go on top, at most 200 stay. The drawer exists only while open, so each
 * opening starts a fresh feed. The server leaves the ids out without `dc:analytics.pii`.
 */
export function LiveDrawer({ property, onClose }: { property: string; onClose: () => void }) {
  // The feed so far: the next poll asks after its cursor and merges into it.
  const [feedRef] = useState<{ current: Feed }>(() => ({ current: { events: [], cursor: null } }));
  const [name, setName] = useState(ALL);
  // The fetcher reads the feed only when the query runs (never during render).
  const query = useQuery({
    // eslint-disable-next-line react-hooks/refs
    ...auxQueryOptions<Feed>({
      module: 'web',
      name: 'live-feed',
      params: { property },
      fetch: async (signal) => {
        const after = feedRef.current.cursor;
        const result = await moduleRequest<Live>('GET', '/api/v1/web/properties/{property}/live', {
          pathParams: { property },
          query: after === null ? {} : { after },
          signal,
        });
        const answer = result.data;
        // An error answer passes through; the data layer raises it.
        if (answer === undefined) return { ...result, data: undefined };
        const seen = new Set(feedRef.current.events.map((e) => e.uuid));
        const fresh = answer.events.filter((e) => !seen.has(e.uuid));
        feedRef.current = {
          events: [...fresh, ...feedRef.current.events].slice(0, LIVE_CAP),
          cursor: answer.cursor ?? after,
        };
        return { ...result, data: feedRef.current };
      },
    }),
    refetchInterval: LIVE_REFRESH_MS,
    refetchIntervalInBackground: false,
    gcTime: 0,
  });
  const events = query.data?.events ?? [];
  const names = [...new Set(events.map((e) => e.event))].sort();
  const shown = name === ALL ? events : events.filter((e) => e.event === name);
  const hasIds = shown.some((e) => ids(e).length > 0);
  return (
    <Drawer
      open
      onOpenChange={(next) => {
        if (!next) onClose();
      }}
    >
      <DrawerContent aria-label="Live events">
        <DrawerHeader>
          <DrawerTitle>Live events</DrawerTitle>
        </DrawerHeader>
        <DrawerBody>
          <div className="flex items-center gap-2">
            <div className="w-56">
              <Choice
                label="Event"
                value={names.includes(name) ? name : ALL}
                options={[
                  { value: ALL, label: 'All events' },
                  ...names.map((n) => ({ value: n, label: n })),
                ]}
                onChange={setName}
              />
            </div>
            <span className="text-fg-3">Newest first, refreshed every 10 seconds</span>
          </div>
          {query.isError ? (
            <p role="alert" className="text-bad-ink">
              The live events could not be loaded.
            </p>
          ) : null}
          <div className="overflow-x-auto">
            <table className="w-full table-fixed border-collapse text-[12.5px]">
              <thead>
                <tr>
                  <th className={`${TH} w-[68px]`}>Time</th>
                  <th className={`${TH} w-32`}>Event</th>
                  <th className={TH}>Path</th>
                  <th className={`${TH} w-[52px]`}>Country</th>
                  <th className={`${TH} w-16`}>Device</th>
                  <th className={`${TH} w-20`}>Referrer</th>
                  {hasIds ? <th className={`${TH} w-32`}>Ids</th> : null}
                </tr>
              </thead>
              <tbody>
                {shown.length === 0 ? (
                  <tr className="group/row">
                    <td colSpan={hasIds ? 7 : 6} className={`${TD} text-center text-fg-3`}>
                      {query.isPending ? 'Loading' : 'No events yet'}
                    </td>
                  </tr>
                ) : (
                  shown.map((e) => (
                    <tr key={e.uuid} className="group/row">
                      <td className={`${TD} whitespace-nowrap tabular-nums text-fg-2`}>
                        {clock(e.timestamp)}
                      </td>
                      <td className={`${TD} font-mono text-[12px] break-all`}>{e.event}</td>
                      <td className={`${TD} font-mono text-[12px] break-all`}>{e.path}</td>
                      <td className={TD}>{e.country}</td>
                      <td className={TD}>{e.device_type}</td>
                      <td className={`${TD} max-w-28 truncate text-fg-2`} title={e.referrer_domain}>
                        {e.referrer_domain || '–'}
                      </td>
                      {hasIds ? (
                        <td className={TD}>
                          {ids(e).map(([label, value]) => (
                            <span key={label} title={label} className="mr-1 font-mono text-[11px]">
                              {value}
                            </span>
                          ))}
                        </td>
                      ) : null}
                    </tr>
                  ))
                )}
              </tbody>
            </table>
          </div>
          <CountryNote />
        </DrawerBody>
      </DrawerContent>
    </Drawer>
  );
}

/** The ids an event carries: present only for callers with the PII data class. */
function ids(e: LiveEvent): [string, string][] {
  const out: [string, string][] = [];
  if (e.visitor_id) out.push(['Visitor', e.visitor_id]);
  if (e.person_id) out.push(['Person', e.person_id]);
  if (e.user_id) out.push(['User', e.user_id]);
  if (e.account_id) out.push(['Account', e.account_id]);
  return out;
}
