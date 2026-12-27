import { useEffect, useState } from 'react';
import { useAllPeople } from '@/shell/sdk';
import { STATUS_OPTIONS, TYPE_OPTIONS } from '../model';
import type { CampaignsSearch } from '../search-params';
import { GROUP_FIELDS, SORT_FIELDS } from '../types';

export const SELECT_CLASS =
  'h-control min-w-0 rounded-sm border border-line-control bg-surface px-2 text-md text-fg hover:border-fg-3 focus:border-accent focus:outline-none';

const ALL = 'all';

/** The mockup's `cpSel`: a native select whose first option is "<Label>: all". */
function FilterSelect({
  label,
  value,
  options,
  onChange,
}: {
  label: string;
  value: string | undefined;
  options: readonly { value: string; label: string }[];
  onChange: (value: string | undefined) => void;
}) {
  return (
    <select
      aria-label={label}
      className={SELECT_CLASS}
      value={value ?? ALL}
      onChange={(event) => {
        onChange(event.target.value === ALL ? undefined : event.target.value);
      }}
    >
      <option value={ALL}>{label}: all</option>
      {options.map((o) => (
        <option key={o.value} value={o.value}>
          {o.label}
        </option>
      ))}
    </select>
  );
}

type Patch = (patch: Partial<CampaignsSearch>) => void;

/** Status, Type and Owner: the mockup's three selects. Owners are people, by name. */
export function PrimaryFilters({ search, patch }: { search: CampaignsSearch; patch: Patch }) {
  const people = useAllPeople();
  const owners = (people.data ?? []).map((p) => ({ value: p.id, label: p.display_name }));
  const single = (csv: string | undefined) => (csv?.includes(',') ? undefined : csv);
  return (
    <>
      <FilterSelect
        label="Status"
        value={single(search.status)}
        options={STATUS_OPTIONS}
        onChange={(status) => {
          patch({ status });
        }}
      />
      <FilterSelect
        label="Type"
        value={single(search.type)}
        options={TYPE_OPTIONS}
        onChange={(type) => {
          patch({ type });
        }}
      />
      <FilterSelect
        label="Owner"
        value={search.owner}
        options={owners}
        onChange={(owner) => {
          patch({ owner });
        }}
      />
    </>
  );
}

/** A text box that commits to the URL after a short pause, and follows the URL when it changes. */
function CommitInput({
  label,
  value,
  placeholder,
  onCommit,
}: {
  label: string;
  value: string | undefined;
  placeholder: string;
  onCommit: (value: string | undefined) => void;
}) {
  // What was typed, and the URL value it was typed over: once the URL moves on (our own commit or
  // an outside change such as clearing the filters) the draft is stale and the URL value shows.
  const [draft, setDraft] = useState<{ text: string; base: string | undefined }>();
  const live = draft !== undefined && draft.base === value;
  const text = draft !== undefined && live ? draft.text : (value ?? '');
  useEffect(() => {
    if (draft === undefined || draft.base !== value || draft.text === (value ?? '')) {
      return undefined;
    }
    const timer = setTimeout(() => {
      onCommit(draft.text.trim() === '' ? undefined : draft.text);
    }, 300);
    return () => {
      clearTimeout(timer);
    };
    // `onCommit` is a new closure per render; the draft is what starts a commit.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [draft]);
  return (
    <input
      type="search"
      aria-label={label}
      placeholder={placeholder}
      className={`${SELECT_CLASS} w-44`}
      value={text}
      onChange={(event) => {
        setDraft({ text: event.target.value, base: value });
      }}
    />
  );
}

const SORT_LABEL: Readonly<Record<(typeof SORT_FIELDS)[number], string>> = {
  name: 'Name',
  start: 'Start date',
  updated_at: 'Last updated',
};

const SORT_OPTIONS = SORT_FIELDS.flatMap((f) => [
  { value: f, label: `${SORT_LABEL[f]}, ascending` },
  { value: `-${f}`, label: `${SORT_LABEL[f]}, descending` },
]);

const GROUP_OPTIONS = GROUP_FIELDS.map((g) => ({
  value: g,
  label: g === 'status' ? 'Status' : 'Type',
}));

/** The controls the plan adds to the mockup's three (R6): channel, text, sort, group by. */
export function ExtraFilters({ search, patch }: { search: CampaignsSearch; patch: Patch }) {
  return (
    <div role="group" aria-label="More filters" className="flex flex-wrap items-center gap-2">
      <CommitInput
        label="Channel"
        placeholder="Channel"
        value={search.channel}
        onCommit={(channel) => {
          patch({ channel });
        }}
      />
      <CommitInput
        label="Search campaigns"
        placeholder="Search key or name"
        value={search.q}
        onCommit={(q) => {
          patch({ q });
        }}
      />
      <select
        aria-label="Sort"
        className={SELECT_CLASS}
        value={search.sort ?? ''}
        onChange={(event) => {
          patch({ sort: event.target.value === '' ? undefined : event.target.value });
        }}
      >
        <option value="">Sort: default</option>
        {SORT_OPTIONS.map((o) => (
          <option key={o.value} value={o.value}>
            {o.label}
          </option>
        ))}
      </select>
      <FilterSelect
        label="Group by"
        value={search.group}
        options={GROUP_OPTIONS}
        onChange={(group) => {
          patch({ group: group as CampaignsSearch['group'] });
        }}
      />
    </div>
  );
}
