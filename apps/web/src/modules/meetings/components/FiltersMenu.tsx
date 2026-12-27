import {
  Button,
  Checkbox,
  Icon,
  Input,
  Popover,
  PopoverContent,
  PopoverTitle,
  PopoverTrigger,
} from '@wrapt/ui';
import { useQuery } from '@tanstack/react-query';
import { X } from 'lucide-react';
import { useEffect, useId, useRef, useState } from 'react';
import { useEntity, usePluginEnabled, useProjectSlug } from '@/shell/sdk';
import { useListSearch } from '../hooks/useListSearch';
import { companySearchQuery, seriesListQuery } from '../requests';
import { activeFilterCount, type ListFilterSearch } from '../search-params';
import { chipClass } from './FilterChip';

/** The languages the filter offers (the API takes the code). */
const LANGUAGES: readonly { code: string; name: string }[] = [
  { code: 'en', name: 'English' },
  { code: 'de', name: 'German' },
  { code: 'es', name: 'Spanish' },
  { code: 'fr', name: 'French' },
  { code: 'pt', name: 'Portuguese' },
  { code: 'ru', name: 'Russian' },
];
const languageName = (code: string): string => LANGUAGES.find((l) => l.code === code)?.name ?? code;

/** Names the picker has shown, so a chip can say "Northwind" before the CRM answers. */
const seen = new Map<string, string>();

const SELECT =
  'h-control w-full rounded-sm border border-line-control bg-surface px-2 text-md text-fg';

function Field({
  label,
  htmlFor,
  children,
}: {
  label: string;
  htmlFor: string;
  children: React.ReactNode;
}) {
  return (
    <div className="flex flex-col gap-1">
      <label htmlFor={htmlFor} className="text-sm font-medium text-fg-2">
        {label}
      </label>
      {children}
    </div>
  );
}

/** A text filter that is sent to the URL a moment after the last key. */
function useDebounced(value: string | undefined, commit: (next: string | undefined) => void) {
  const [draft, setDraft] = useState(value ?? '');
  const sent = useRef(value ?? '');
  const timer = useRef<ReturnType<typeof setTimeout> | undefined>(undefined);
  useEffect(() => {
    if ((value ?? '') !== sent.current) {
      sent.current = value ?? '';
      setDraft(value ?? '');
    }
  }, [value]);
  useEffect(
    () => () => {
      clearTimeout(timer.current);
    },
    [],
  );
  return [
    draft,
    (next: string): void => {
      setDraft(next);
      clearTimeout(timer.current);
      timer.current = setTimeout(() => {
        sent.current = next;
        commit(next === '' ? undefined : next);
      }, 300);
    },
  ] as const;
}

/** Finds a CRM company by name; the answer is its key, which the list API filters by. */
function CompanyField({
  value,
  onPick,
}: {
  value: string | undefined;
  onPick: (ref: string | undefined) => void;
}) {
  const id = useId();
  const [text, setText] = useState('');
  const found = useQuery({ ...companySearchQuery(text.trim()), enabled: text.trim() !== '' });
  const name = useCompanyName(value);
  return (
    <Field label="Company" htmlFor={id}>
      <Input
        id={id}
        type="search"
        autoComplete="off"
        placeholder={value ? (name ?? 'A company') : 'Search companies'}
        value={text}
        onChange={(e) => {
          setText(e.target.value);
        }}
      />
      {text.trim() !== '' && (found.data?.length ?? 0) > 0 && (
        <ul
          role="listbox"
          aria-label="Companies"
          className="flex flex-col rounded-sm border border-line"
        >
          {found.data?.map((hit) => (
            <li key={hit.ref} role="presentation">
              <button
                type="button"
                role="option"
                aria-selected={hit.ref === value}
                className="flex h-control w-full items-center px-2 text-left text-md hover:bg-hover"
                onClick={() => {
                  seen.set(hit.ref, hit.title);
                  onPick(hit.ref);
                  setText('');
                }}
              >
                {hit.title}
              </button>
            </li>
          ))}
        </ul>
      )}
    </Field>
  );
}

/** A company's name: what the picker showed, or what the CRM says about its key. */
function useCompanyName(ref: string | undefined): string | undefined {
  // A company is a CRM entity: while that plugin is not enabled nothing is asked (PL7).
  const crm = usePluginEnabled('crm');
  const entity = useEntity(crm ? (ref ?? '') : '');
  const title = (entity.data as { title?: string } | undefined)?.title;
  return ref === undefined ? undefined : (seen.get(ref) ?? title);
}

/**
 * The Filters button of the Calls list and its panel: company, "only my calls", topic, series,
 * dates, language and open action items. Each is a URL param (`?series=&from=`); the chips next to
 * the button stay as the mockup has them.
 */
export function FiltersMenu({ search }: { search: ListFilterSearch }) {
  const setSearch = useListSearch();
  const crm = usePluginEnabled('crm');
  const count = activeFilterCount(search);
  const ids = {
    mine: useId(),
    open: useId(),
    topic: useId(),
    series: useId(),
    from: useId(),
    to: useId(),
    language: useId(),
  };
  const project = useProjectSlug();
  const series = useQuery(seriesListQuery(project));
  const [topic, typeTopic] = useDebounced(search.topic, (next) => {
    setSearch({ topic: next });
  });
  return (
    <Popover>
      <PopoverTrigger
        render={
          <button type="button" className={chipClass(count > 0)}>
            Filters
            {count > 0 && <span className="font-mono text-2xs opacity-70"> {count}</span>}
          </button>
        }
      />
      <PopoverContent aria-label="Filters" className="w-80 gap-3">
        <PopoverTitle>Filters</PopoverTitle>
        {crm ? (
          <CompanyField
            value={search.company}
            onPick={(company) => {
              setSearch({ company });
            }}
          />
        ) : null}
        <label htmlFor={ids.mine} className="flex items-center gap-2 text-md">
          <Checkbox
            id={ids.mine}
            checked={search.participant === 'me'}
            onCheckedChange={(checked) => {
              setSearch({ participant: checked ? 'me' : undefined });
            }}
          />
          Only my calls
        </label>
        <Field label="Topic" htmlFor={ids.topic}>
          <Input
            id={ids.topic}
            placeholder="A topic, such as pricing"
            value={topic}
            onChange={(e) => {
              typeTopic(e.target.value);
            }}
          />
        </Field>
        <Field label="Series" htmlFor={ids.series}>
          <select
            id={ids.series}
            className={SELECT}
            value={search.series ?? ''}
            onChange={(e) => {
              setSearch({ series: e.target.value === '' ? undefined : e.target.value });
            }}
          >
            <option value="">Any series</option>
            {(series.data ?? []).map((s) => (
              <option key={s.id} value={s.id}>
                {s.title}
              </option>
            ))}
          </select>
        </Field>
        <div className="grid grid-cols-2 gap-2">
          <Field label="From" htmlFor={ids.from}>
            <Input
              id={ids.from}
              type="date"
              value={search.from ?? ''}
              onChange={(e) => {
                setSearch({ from: e.target.value === '' ? undefined : e.target.value });
              }}
            />
          </Field>
          <Field label="To" htmlFor={ids.to}>
            <Input
              id={ids.to}
              type="date"
              value={search.to ?? ''}
              onChange={(e) => {
                setSearch({ to: e.target.value === '' ? undefined : e.target.value });
              }}
            />
          </Field>
        </div>
        <Field label="Language" htmlFor={ids.language}>
          <select
            id={ids.language}
            className={SELECT}
            value={search.language ?? ''}
            onChange={(e) => {
              setSearch({ language: e.target.value === '' ? undefined : e.target.value });
            }}
          >
            <option value="">Any language</option>
            {LANGUAGES.map((l) => (
              <option key={l.code} value={l.code}>
                {l.name}
              </option>
            ))}
          </select>
        </Field>
        <label htmlFor={ids.open} className="flex items-center gap-2 text-md">
          <Checkbox
            id={ids.open}
            checked={search.open === true}
            onCheckedChange={(checked) => {
              setSearch({ open: checked ? true : undefined });
            }}
          />
          With open action items
        </label>
        <Button
          size="sm"
          variant="ghost"
          disabled={count === 0}
          className="self-start"
          onClick={clearAll(setSearch)}
        >
          Clear all
        </Button>
      </PopoverContent>
    </Popover>
  );
}

const clearAll = (setSearch: ReturnType<typeof useListSearch>) => (): void => {
  setSearch({
    company: undefined,
    participant: undefined,
    topic: undefined,
    series: undefined,
    from: undefined,
    to: undefined,
    language: undefined,
    open: undefined,
  });
};

function ActiveChip({ label, onRemove }: { label: string; onRemove: () => void }) {
  return (
    <button
      type="button"
      aria-label={`Remove filter ${label}`}
      onClick={onRemove}
      className={chipClass(true)}
    >
      {label}
      <Icon icon={X} size={11} />
    </button>
  );
}

/** What is on, one removable chip each, under the chips (nothing when nothing is on). */
export function ActiveFilters({ search }: { search: ListFilterSearch }) {
  const setSearch = useListSearch();
  const project = useProjectSlug();
  const series = useQuery(seriesListQuery(project));
  const company = useCompanyName(search.company);
  if (activeFilterCount(search) === 0) return null;
  const drop = (key: keyof ListFilterSearch) => (): void => {
    setSearch({ [key]: undefined });
  };
  return (
    <div role="group" aria-label="Active filters" className="flex flex-wrap items-center gap-1.5">
      {search.company && (
        <ActiveChip label={`Company: ${company ?? 'a company'}`} onRemove={drop('company')} />
      )}
      {search.participant && (
        <ActiveChip
          label={`Participant: ${search.participant === 'me' ? 'me' : 'a person'}`}
          onRemove={drop('participant')}
        />
      )}
      {search.topic && <ActiveChip label={`Topic: ${search.topic}`} onRemove={drop('topic')} />}
      {search.series && (
        <ActiveChip
          label={`Series: ${series.data?.find((s) => s.id === search.series)?.title ?? 'a series'}`}
          onRemove={drop('series')}
        />
      )}
      {search.from && <ActiveChip label={`From: ${search.from}`} onRemove={drop('from')} />}
      {search.to && <ActiveChip label={`To: ${search.to}`} onRemove={drop('to')} />}
      {search.language && (
        <ActiveChip
          label={`Language: ${languageName(search.language)}`}
          onRemove={drop('language')}
        />
      )}
      {search.open && <ActiveChip label="Open action items" onRemove={drop('open')} />}
    </div>
  );
}
