import { Button, cn } from '@wrapt/ui';
import { useQueries, useQuery } from '@tanstack/react-query';
import { useState, type MouseEvent } from 'react';
import { Panel, TD, TH, useCurrentUser } from '@/shell/sdk';
import { annotationsPageQuery, dashboardsQuery, type AnnotationFilters } from '../api';
import { KINDS, RESTRICTED_LABEL, whenText } from '../changes';
import type { ProductSearch } from '../search-params';
import type { Annotation } from '../types';
import { useSetSearch } from '../use-set-search';
import { AnnotationDialog } from './AnnotationDialog';
import { CsvButton } from './CsvButton';
import { AnnotationDrawer } from './AnnotationDrawer';
import { SourceText, TAG } from './ChangesParts';
import { Choice, pickDashboard } from './insight-parts';
import { ProductFrame } from './ProductFrame';
import { RefChip } from './RefChip';

const ALL = '__all';

/** `/product/changes`: the annotation registry (mockup table, PRD-07 §6 Changes). */
export function ChangesTab({ search }: { search: ProductSearch }) {
  const filters: AnnotationFilters = {
    ...(search.kind ? { kind: search.kind } : {}),
    ...(search.namespace ? { namespace: search.namespace } : {}),
  };
  // A new filter starts the pages again.
  return (
    <Changes
      key={`${search.kind ?? ''}|${search.namespace ?? ''}`}
      search={search}
      filters={filters}
    />
  );
}

function Changes({ search, filters }: { search: ProductSearch; filters: AnnotationFilters }) {
  const setSearch = useSetSearch();
  const me = useCurrentUser();
  const [creating, setCreating] = useState(false);
  // The server lists newest first; each "Load more" adds the page after the last cursor.
  const [more, setMore] = useState<string[]>([]);
  const pages = useQueries({
    queries: [
      annotationsPageQuery(filters, undefined),
      ...more.map((cursor) => annotationsPageQuery(filters, cursor)),
    ],
  });
  const dashboards = useQuery(dashboardsQuery());
  const dashboard = pickDashboard(dashboards.data, search.dashboard);

  const next = pages[pages.length - 1]?.data?.next_cursor ?? undefined;

  // A change made while the pages load can shift one row onto the next page: show it once.
  const byId = new Map<string, Annotation>();
  for (const page of pages) for (const a of page.data?.items ?? []) byId.set(a.id, a);
  const rows = [...byId.values()];

  const failed = pages[0]?.isError === true;
  const loading = !failed && pages.some((p) => p.isPending);
  const nextCursor = loading ? undefined : next;
  const canCreate = me.role !== 'guest';

  const found = new Set<string>();
  if (dashboard?.namespace) found.add(dashboard.namespace);
  if (search.namespace) found.add(search.namespace);
  for (const a of rows) if (a.namespace) found.add(a.namespace);
  const namespaces = [...found].sort((a, b) => a.localeCompare(b));

  const controls = (
    <div className="flex items-center gap-2">
      <Choice
        label="Kind"
        value={search.kind ?? ALL}
        options={[{ value: ALL, label: 'All kinds' }, ...KINDS]}
        onChange={(value) => {
          setSearch({ kind: value === ALL ? undefined : value });
        }}
        className="h-7 w-auto min-w-32"
      />
      <Choice
        label="Namespace"
        value={search.namespace ?? ALL}
        options={[
          { value: ALL, label: 'All namespaces' },
          ...namespaces.map((n) => ({ value: n, label: n })),
        ]}
        onChange={(value) => {
          setSearch({ namespace: value === ALL ? undefined : value });
        }}
        className="h-7 w-auto min-w-36"
      />
      {canCreate ? (
        <Button
          size="sm"
          variant="primary"
          onClick={() => {
            setCreating(true);
          }}
        >
          New annotation
        </Button>
      ) : null}
    </div>
  );

  return (
    <ProductFrame namespace={search.namespace} actions={controls}>
      <Panel
        title="Changes"
        note="Releases, tests, campaigns and incidents that can move a metric"
        actions={
          <CsvButton
            name={['changes', search.kind ?? '', search.namespace ?? '']}
            header={['Date', 'Kind', 'Change', 'Ref', 'Namespace', 'Source']}
            rows={rows.map((a) => [
              a.at,
              a.kind,
              a.restricted ? RESTRICTED_LABEL : a.label,
              a.restricted ? '' : (a.ref ?? ''),
              a.namespace ?? '',
              a.restricted ? '' : a.source,
            ])}
          />
        }
      >
        {failed ? (
          <p role="alert" className="py-2 text-bad-ink">
            The changes could not be loaded.
          </p>
        ) : loading && rows.length === 0 ? (
          <p role="status" className="py-2 text-fg-3">
            Loading
          </p>
        ) : rows.length === 0 ? (
          <p className="py-2 text-fg-3">No changes match.</p>
        ) : (
          <div className="overflow-x-auto">
            <table className="w-full border-collapse text-[12.5px]">
              <thead>
                <tr>
                  <th className={TH}>Date</th>
                  <th className={TH}>Kind</th>
                  <th className={TH}>Change</th>
                  <th className={TH}>Namespace</th>
                  <th className={TH}>Source</th>
                </tr>
              </thead>
              <tbody>
                {rows.map((a) => (
                  <Row
                    key={a.id}
                    annotation={a}
                    onOpen={() => {
                      setSearch({ annotation: a.id });
                    }}
                  />
                ))}
              </tbody>
            </table>
          </div>
        )}
        {nextCursor !== undefined ? (
          <div className="flex justify-center pt-3">
            <Button
              size="sm"
              onClick={() => {
                setMore((c) => [...c, nextCursor]);
              }}
            >
              Load more
            </Button>
          </div>
        ) : null}
      </Panel>
      {creating ? (
        <AnnotationDialog
          namespace={dashboard?.namespace}
          onClose={() => {
            setCreating(false);
          }}
        />
      ) : null}
      {search.annotation ? (
        <AnnotationDrawer
          id={search.annotation}
          onClose={() => {
            setSearch({ annotation: undefined });
          }}
        />
      ) : null}
    </ProductFrame>
  );
}

const INTERACTIVE = 'a, button, [role="button"], input, select';

function Row({ annotation: a, onOpen }: { annotation: Annotation; onOpen: () => void }) {
  const restricted = a.restricted;
  const label = restricted ? RESTRICTED_LABEL : a.label;
  // Mockup `tr.click`: the row opens the item; its own chip and links keep their own click.
  const click = (event: MouseEvent<HTMLTableRowElement>): void => {
    const hit = (event.target as HTMLElement).closest(INTERACTIVE);
    if (hit === null || hit.hasAttribute('data-open')) onOpen();
  };
  return (
    <tr onClick={click} className="group/row cursor-pointer hover:[&>td]:bg-hover">
      <td className={cn(TD, 'whitespace-nowrap text-fg-2')}>{whenText({ ...a, ends_at: null })}</td>
      <td className={TD}>
        <span className={TAG}>{a.kind}</span>
      </td>
      <td className={TD}>
        <div className="flex min-w-0 items-center gap-2">
          {!restricted && a.ref ? <RefChip refId={a.ref} /> : null}
          <button
            type="button"
            data-open
            className="min-w-0 cursor-pointer truncate rounded-sm text-left text-fg hover:underline focus-visible:outline-2 focus-visible:outline-accent"
          >
            {label}
          </button>
        </div>
      </td>
      <td className={cn(TD, 'text-fg-2')}>{a.namespace ?? 'All'}</td>
      <td className={cn(TD, 'text-fg-2')}>
        <SourceText annotation={a} />
      </td>
    </tr>
  );
}
