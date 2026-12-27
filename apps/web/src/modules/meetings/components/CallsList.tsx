import { Button, Icon, Input } from '@wrapt/ui';
import { Search } from 'lucide-react';
import { useEffect, useRef, useState } from 'react';
import { useCallsList } from '../hooks/useCallsList';
import { useListSearch } from '../hooks/useListSearch';
import { groupMeetings } from '../format';
import { activeFilterCount, type CallFilter, type ListKeep } from '../search-params';
import { CallRow } from './CallRow';
import { ConnectSource } from './ConnectSource';
import { FilterChip as Chip } from './FilterChip';
import { ActiveFilters, FiltersMenu } from './FiltersMenu';

const CHIPS: readonly { id: CallFilter | undefined; label: string }[] = [
  { id: undefined, label: 'All' },
  { id: 'customer', label: 'Customer' },
  { id: 'internal', label: 'Internal' },
  { id: 'zoom', label: 'Zoom' },
  { id: 'meet', label: 'Google Meet' },
];

/** The search is sent to the URL a moment after the last key (D23). */
const SEARCH_DELAY_MS = 250;

/**
 * The left column (mockup `.list`): the search field, the chips and the calls in Today, This week
 * and Earlier groups. A search shows the meetings the search found, with the line that matched.
 */
export function CallsList({
  selectedKey,
  search,
}: {
  selectedKey: string | undefined;
  /** The list's search text, chip and filters (the URL). */
  search: ListKeep;
}) {
  const { q, filter } = search;
  const list = useCallsList(search);
  const filtered = activeFilterCount(search) > 0;
  const setSearch = useListSearch();
  const [draft, setDraft] = useState(q ?? '');
  const sent = useRef(q ?? '');
  const timer = useRef<ReturnType<typeof setTimeout> | undefined>(undefined);
  useEffect(() => {
    // A search set from elsewhere (a topic tag) shows in the box; our own echo does not.
    if ((q ?? '') !== sent.current) {
      sent.current = q ?? '';
      setDraft(q ?? '');
    }
  }, [q]);
  useEffect(
    () => () => {
      clearTimeout(timer.current);
    },
    [],
  );
  const type = (value: string): void => {
    setDraft(value);
    clearTimeout(timer.current);
    timer.current = setTimeout(() => {
      sent.current = value;
      setSearch({ q: value === '' ? undefined : value });
    }, SEARCH_DELAY_MS);
  };

  const groups = groupMeetings(list.rows.map((r) => ({ ...r, ...r.meeting })));
  const text = (q ?? '').trim();

  return (
    <section
      aria-label="Calls"
      className="min-h-0 overflow-y-auto border-b border-line bg-bg min-[861px]:border-r min-[861px]:border-b-0 max-[860px]:max-h-75"
    >
      <div className="sticky top-0 z-[2] flex flex-col gap-2.5 border-b border-line bg-bg px-4 pt-3.5 pb-2.5">
        <div className="relative flex items-center">
          <span className="pointer-events-none absolute left-2.25 flex text-fg-3">
            <Icon icon={Search} size={14} />
          </span>
          <Input
            type="search"
            aria-label="Search meetings"
            placeholder="Search titles, topics, transcripts"
            value={draft}
            onChange={(e) => {
              type(e.target.value);
            }}
            className="w-full pl-7.5"
          />
        </div>
        <div role="group" aria-label="Filter calls" className="flex flex-wrap items-center gap-1.5">
          {CHIPS.map((chip) => (
            <Chip
              key={chip.label}
              active={filter === chip.id}
              onClick={() => {
                setSearch({ filter: chip.id });
              }}
            >
              {chip.label}
            </Chip>
          ))}
          <FiltersMenu search={search} />
        </div>
        <ActiveFilters search={search} />
      </div>

      {list.status === 'pending' && (
        <div
          role="status"
          aria-label="Loading calls"
          className="m-4 h-24 animate-pulse rounded-md bg-sunken motion-reduce:animate-none"
        />
      )}
      {(list.status === 'error' || list.searchFailed) && (
        <div role="alert" className="flex flex-col items-start gap-2 px-4 py-4 text-sm text-fg-2">
          <span>
            {list.searchFailed ? 'Could not search the calls.' : 'Could not load the calls.'}
          </span>
          <Button size="sm" onClick={list.refetch}>
            Try again
          </Button>
        </div>
      )}
      {list.status === 'success' &&
        !list.searchFailed &&
        (groups.length === 0 ? (
          list.waiting ? (
            <div
              role="status"
              aria-label="Searching"
              className="m-4 h-12 animate-pulse rounded-md bg-sunken motion-reduce:animate-none"
            />
          ) : (
            <div className="px-4 py-7 text-center text-fg-3">
              {text !== ''
                ? `No meeting mentions “${text}”.`
                : filtered
                  ? 'No calls match these filters.'
                  : 'No calls yet.'}
              {text === '' && !filtered && <ConnectSource />}
            </div>
          )
        ) : (
          groups.map((group) => (
            <div key={group.label} role="group" aria-label={group.label}>
              <div className="px-4 pt-3 pb-1 text-2xs font-medium tracking-eyebrow text-fg-3 uppercase">
                {group.label}
              </div>
              {group.items.map((item) => (
                <CallRow
                  key={item.meeting.key}
                  meeting={item.meeting}
                  hit={item.hit}
                  selected={item.meeting.key === selectedKey}
                  terms={list.terms}
                  keep={search}
                />
              ))}
            </div>
          ))
        ))}
      {list.hasMore && (
        <div className="px-4 py-3">
          <Button size="sm" variant="ghost" onClick={list.more}>
            Show more
          </Button>
        </div>
      )}
    </section>
  );
}
