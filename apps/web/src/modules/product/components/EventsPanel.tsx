import { formatNumber } from '@wrapt/charts';
import { useQuery } from '@tanstack/react-query';
import { useState } from 'react';
import { PersonName, Panel, TD, TH } from '@/shell/sdk';
import { registryEventsQuery } from '../api';
import type { CatalogEvent } from '../types';
import { useSetSearch } from '../use-set-search';
import { Choice } from './insight-parts';
import { CsvButton } from './CsvButton';
import { EVENT_STATUS_TEXT, EventStatusTag, eventParam, when } from './EventParts';

const ALL = '__all';
const STATUSES = [
  { value: ALL, label: 'All statuses' },
  ...(['active', 'draft', 'deprecated', 'blocked'] as const).map((s) => ({
    value: s,
    label: EVENT_STATUS_TEXT[s],
  })),
  { value: 'unregistered', label: 'Not in the registry' },
] as const;
type Filter = (typeof STATUSES)[number]['value'];

const matches = (e: CatalogEvent, filter: Filter): boolean =>
  filter === ALL ||
  (filter === 'unregistered' ? !e.registered : e.registered && e.status === filter);

/**
 * The event registry of the Catalog (PRD-07 PA-FR-07 to PA-FR-13): every event the registry or the
 * last seven days know, with its status, owner, declared properties, seven-day volume and last
 * seen. A row opens the definition drawer (`?event=`). The mockup has no such table, so it uses
 * the Catalog's own frame and table tokens.
 */
export function EventsPanel() {
  const setSearch = useSetSearch();
  const [filter, setFilter] = useState<Filter>(ALL);
  const list = useQuery(registryEventsQuery());
  const rows = [...(list.data ?? [])]
    .filter((e) => matches(e, filter))
    .sort((a, b) => b.volume_7d - a.volume_7d || a.event.localeCompare(b.event));
  const namespaces = new Set((list.data ?? []).map((e) => e.namespace));
  return (
    <Panel
      title="Events"
      note="Last 7 days"
      actions={
        <span className="flex items-center gap-1.5">
          <Choice
            label="Event status"
            value={filter}
            options={STATUSES}
            onChange={setFilter}
            className="h-6.5 w-40"
          />
          <CsvButton
            name={['events']}
            header={['Event', 'Namespace', 'Status', 'Properties', 'Volume 7d', 'Last seen']}
            rows={rows.map((e) => [
              e.event,
              e.namespace,
              e.registered && e.status ? EVENT_STATUS_TEXT[e.status] : 'Not in the registry',
              String(e.property_count),
              String(e.volume_7d),
              e.last_seen ?? '',
            ])}
          />
        </span>
      }
    >
      {list.isError ? (
        <p role="alert" className="py-2 text-bad-ink">
          The events could not be loaded.
        </p>
      ) : list.isPending ? (
        <p role="status" className="py-2 text-fg-3">
          Loading
        </p>
      ) : rows.length === 0 ? (
        <p className="py-2 text-fg-3">No events match.</p>
      ) : (
        <div className="overflow-x-auto">
          <table className="w-full border-collapse text-[12.5px]">
            <thead>
              <tr>
                <th className={TH}>Event</th>
                {namespaces.size > 1 ? <th className={TH}>Namespace</th> : null}
                <th className={TH}>Status</th>
                <th className={TH}>Owner</th>
                <th className={`${TH} text-right`}>Properties</th>
                <th className={`${TH} text-right`}>Volume, 7d</th>
                <th className={TH}>Last seen</th>
              </tr>
            </thead>
            <tbody>
              {rows.map((e) => (
                <tr
                  key={eventParam(e)}
                  className="group/row cursor-pointer hover:[&>td]:bg-hover"
                  onClick={() => {
                    setSearch({ event: eventParam(e) });
                  }}
                >
                  <td className={TD}>
                    <button
                      type="button"
                      className="cursor-pointer text-left font-mono text-[12px] hover:underline focus-visible:outline-2 focus-visible:outline-accent"
                      onClick={(event) => {
                        event.stopPropagation();
                        setSearch({ event: eventParam(e) });
                      }}
                    >
                      {e.event}
                    </button>
                  </td>
                  {namespaces.size > 1 ? (
                    <td className={`${TD} text-fg-2`}>{e.namespace}</td>
                  ) : null}
                  <td className={TD}>
                    <EventStatusTag status={e.registered ? e.status : null} />
                  </td>
                  <td className={`${TD} text-fg-2`}>
                    {e.owner_id ? <PersonName userId={e.owner_id} /> : '–'}
                  </td>
                  <td className={`${TD} text-right tabular-nums`}>
                    {e.registered ? e.property_count : '–'}
                  </td>
                  <td className={`${TD} text-right tabular-nums`}>{formatNumber(e.volume_7d)}</td>
                  <td className={`${TD} whitespace-nowrap text-fg-2`}>{when(e.last_seen)}</td>
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      )}
    </Panel>
  );
}
