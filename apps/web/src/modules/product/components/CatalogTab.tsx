import { Input } from '@wrapt/ui';
import { useQuery } from '@tanstack/react-query';
import { Link, useRouter } from '@tanstack/react-router';
import { useEffect, useState, type MouseEvent } from 'react';
import { PersonName, Panel, TD, TH } from '@/shell/sdk';
import { catalogMetricsQuery, type CatalogFilters } from '../api';
import type { ProductSearch } from '../search-params';
import type { MetricSummary } from '../types';
import { useSetSearch } from '../use-set-search';
import { Choice } from './insight-parts';
import { CertifiedBadge, StatusTag, versionText } from './metric-parts';
import { CsvButton } from './CsvButton';
import { EventDrawer } from './EventDrawer';
import { parseEvent } from './EventParts';
import { EventsPanel } from './EventsPanel';
import { ProductFrame } from './ProductFrame';

const ALL = '__all';
const SEARCH_DELAY_MS = 200;

const STATUSES = [
  { value: ALL, label: 'All statuses' },
  { value: 'certified', label: 'Certified' },
  { value: 'draft', label: 'Draft' },
  { value: 'deprecated', label: 'Deprecated' },
];
const SOURCES = [
  { value: ALL, label: 'All sources' },
  { value: 'product', label: 'Product' },
  { value: 'web', label: 'Web' },
  { value: 'revenue', label: 'Revenue' },
];

/** `/product/catalog`: the metric catalog (PA-FR-24): search, filters and a row per metric. */
export function CatalogTab({ search }: { search: ProductSearch }) {
  const setSearch = useSetSearch();
  const filters: CatalogFilters = {
    q: search.q,
    status: search.status,
    source: search.source,
    tag: search.tag,
  };
  const list = useQuery(catalogMetricsQuery(filters));
  // The unfiltered list names the tags to offer, so a filter never hides its own alternatives.
  const everything = useQuery(catalogMetricsQuery());
  const tags = [
    ...new Set([
      ...(everything.data?.items ?? []).flatMap((m) => m.tags),
      ...(search.tag ? [search.tag] : []),
    ]),
  ].sort((a, b) => a.localeCompare(b));

  // The text is typed locally and reaches the URL (and the request) after a pause.
  const [text, setText] = useState(search.q ?? '');
  useEffect(() => {
    const wanted = text.trim() === '' ? undefined : text.trim();
    if (wanted === search.q) return;
    const timer = setTimeout(() => {
      setSearch({ q: wanted });
    }, SEARCH_DELAY_MS);
    return () => {
      clearTimeout(timer);
    };
  }, [text, search.q, setSearch]);

  const controls = (
    <div className="flex items-center gap-2">
      <Input
        type="search"
        aria-label="Search metrics"
        placeholder="Search metrics"
        value={text}
        onChange={(e) => {
          setText(e.target.value);
        }}
        className="h-7 w-52"
      />
      <Choice
        label="Status"
        value={search.status ?? ALL}
        options={STATUSES}
        onChange={(v) => {
          setSearch({ status: v === ALL ? undefined : v });
        }}
        className="h-7 w-auto min-w-32"
      />
      <Choice
        label="Source"
        value={search.source ?? ALL}
        options={SOURCES}
        onChange={(v) => {
          setSearch({ source: v === ALL ? undefined : v });
        }}
        className="h-7 w-auto min-w-32"
      />
      <Choice
        label="Tag"
        value={search.tag ?? ALL}
        options={[{ value: ALL, label: 'All tags' }, ...tags.map((t) => ({ value: t, label: t }))]}
        onChange={(v) => {
          setSearch({ tag: v === ALL ? undefined : v });
        }}
        className="h-7 w-auto min-w-28"
      />
    </div>
  );

  const items = list.data?.items ?? [];
  const event = parseEvent(search.event);
  return (
    <ProductFrame namespace={undefined} actions={controls}>
      <div className="grid gap-4">
        <Panel
          title="Catalog"
          actions={
            <CsvButton
              name={['catalog']}
              header={['Metric', 'Key', 'Status', 'Version', 'Certified version', 'Source', 'Tags']}
              rows={items.map((m) => [
                m.name,
                m.key,
                m.status,
                String(m.current_version),
                m.certified_version == null ? '' : String(m.certified_version),
                m.source,
                m.tags.join(' '),
              ])}
            />
          }
        >
          {list.isError ? (
            <p role="alert" className="py-2 text-bad-ink">
              The catalog could not be loaded.
            </p>
          ) : list.isPending ? (
            <p role="status" className="py-2 text-fg-3">
              Loading
            </p>
          ) : items.length === 0 ? (
            <p className="py-2 text-fg-3">No metrics match.</p>
          ) : (
            <div className="overflow-x-auto">
              <table className="w-full border-collapse text-[12.5px]">
                <thead>
                  <tr>
                    <th className={TH}>Metric</th>
                    <th className={TH}>Key</th>
                    <th className={TH}>Owner</th>
                    <th className={TH}>Version</th>
                    <th className={TH}>Status</th>
                    <th className={`${TH} text-right`}>Used by</th>
                  </tr>
                </thead>
                <tbody>
                  {items.map((m) => (
                    <Row key={m.key} metric={m} />
                  ))}
                </tbody>
              </table>
            </div>
          )}
        </Panel>
        <EventsPanel />
      </div>
      {event ? (
        <EventDrawer
          namespace={event.namespace}
          name={event.name}
          onClose={() => {
            setSearch({ event: undefined });
          }}
        />
      ) : null}
    </ProductFrame>
  );
}

const INTERACTIVE = 'a, button, [role="button"], input, select';

function Row({ metric: m }: { metric: MetricSummary }) {
  const router = useRouter();
  // Mockup `tr.click`: the row opens the metric; its own link keeps its click.
  const click = (event: MouseEvent<HTMLTableRowElement>): void => {
    if ((event.target as HTMLElement).closest(INTERACTIVE) !== null) return;
    void router.navigate({ to: '/product/metrics/$key', params: { key: m.key } });
  };
  return (
    <tr onClick={click} className="group/row cursor-pointer hover:[&>td]:bg-hover">
      <td className={TD}>
        <div className="flex min-w-0 items-center gap-1.5">
          <Link
            to="/product/metrics/$key"
            params={{ key: m.key }}
            className="min-w-0 truncate rounded-sm font-medium text-fg hover:underline focus-visible:outline-2 focus-visible:outline-accent"
          >
            {m.name}
          </Link>
          {m.status === 'certified' ? <CertifiedBadge /> : null}
        </div>
      </td>
      <td className={`${TD} font-mono text-xs text-fg-2`}>{m.key}</td>
      <td className={`${TD} text-fg-2`}>{m.owner_id ? <PersonName userId={m.owner_id} /> : '–'}</td>
      <td className={`${TD} whitespace-nowrap text-fg-2`}>
        {versionText(m.current_version, m.certified_version)}
      </td>
      <td className={TD}>
        <StatusTag status={m.status} />
      </td>
      <td className={`${TD} text-right tabular-nums text-fg-2`}>{m.usage_count ?? 0}</td>
    </tr>
  );
}
