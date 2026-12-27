import { Button, Menu, MenuContent, MenuItem, MenuTrigger } from '@wrapt/ui';
import { useInfiniteQuery, useMutation } from '@tanstack/react-query';
import { useRouter, useRouterState } from '@tanstack/react-router';
import { useState } from 'react';
import { isStepUpRequired, useStepUp } from '@/shell/auth/StepUp';
import { downloadBlob } from '@/shell/download';
import { adminSearchSchema, type AdminSearch } from '@/shell/routes/search-params';
import { SectionFrame } from '@/shell/settings/SectionFrame';
import { useShellServices } from '@/shell/services';
import { EmptyState, ErrorState, LoadingState } from '@/shell/states/States';
import { auditExportErrorMessage, auditListQuery, exportAudit, type ExportFormat } from './api';
import { AuditDrawer } from './AuditDrawer';
import { AuditFilterBar } from './AuditFilterBar';
import { AuditActor, AuditSubject, categoryLabels, Outcome } from './AuditValues';
import { auditDateTime, auditFilterSearch, rangeLabels, resolveAuditFilters } from './search';

type AuditExporter = typeof exportAudit;

/** URL-driven Audit view. An embedding host can supply its binary export transport. */
export function AuditSection({ exporter = exportAudit }: { exporter?: AuditExporter }) {
  const router = useRouter();
  const raw = useRouterState({ select: (state) => state.location.search });
  const search = adminSearchSchema.parse(raw);
  const { bootstrap } = useShellServices();
  const zone = bootstrap.preferences.time_zone ?? bootstrap.user.timezone;
  const [refresh, setRefresh] = useState(0);
  const [rangeError, setRangeError] = useState<string>();
  const [invoker, setInvoker] = useState<HTMLElement | null>(null);
  const changeSearch = (patch: Partial<AdminSearch>) => {
    void router.navigate({
      to: '.',
      search: (previous: Record<string, unknown>) => ({ ...previous, ...patch }),
      resetScroll: false,
    } as never);
  };
  const filters = auditFilterSearch(search);
  return (
    <SectionFrame
      title="Audit"
      lead="Security, domain writes, sensitive reads and agent calls across Wrapt."
    >
      <AuditFilterBar
        key={JSON.stringify([zone, search.range, search.from, search.to])}
        search={search}
        zone={zone}
        onChange={changeSearch}
        onRangeError={setRangeError}
      />
      {rangeError && (
        <p role="alert" className="text-sm text-bad-ink">
          {rangeError}
        </p>
      )}
      <AuditTraversal
        key={`${JSON.stringify(filters)}:${String(refresh)}`}
        traversal={refresh}
        search={search}
        zone={zone}
        invalid={Boolean(rangeError)}
        exporter={exporter}
        onRefresh={() => {
          setRefresh((value) => value + 1);
        }}
        onOpen={(entry, element) => {
          if (element) setInvoker(element);
          changeSearch({ entry });
        }}
      />
      {search.entry && (
        <AuditDrawer
          id={search.entry}
          zone={zone}
          invoker={invoker}
          onOpen={(entry) => {
            changeSearch({ entry });
          }}
          onClose={() => {
            changeSearch({ entry: undefined });
          }}
        />
      )}
    </SectionFrame>
  );
}

/** A keyed mount owns one fixed set of bounds, even while the URL's drawer changes. */
function AuditTraversal({
  search,
  zone,
  invalid,
  onRefresh,
  onOpen,
  exporter,
  traversal,
}: {
  search: AdminSearch;
  zone: string;
  invalid: boolean;
  onRefresh: () => void;
  onOpen: (id: string, element?: HTMLElement) => void;
  exporter: AuditExporter;
  traversal: number;
}) {
  const { api } = useShellServices();
  const [filters] = useState(() => resolveAuditFilters(search, Date.now()));
  const badBounds = Boolean(
    filters.from && filters.to && Date.parse(filters.from) >= Date.parse(filters.to),
  );
  const query = useInfiniteQuery({
    ...auditListQuery(api, filters, traversal),
    enabled: !badBounds,
  });
  const stepUp = useStepUp();
  const exportFile = useMutation({
    mutationFn: (format: ExportFormat) => exporter(api, filters, format),
    retry: false,
  });
  const rows = query.data?.pages.flatMap((page) => page.items) ?? [];
  const showing =
    search.range && search.range !== 'custom'
      ? rangeLabels[search.range]
      : search.range === 'custom' || filters.from || filters.to
        ? 'Custom range'
        : 'Any time';
  return (
    <>
      <div className="flex flex-wrap items-center justify-between gap-2">
        <p className="text-sm text-fg-2">
          Showing {showing}
          {filters.from || filters.to
            ? ` · ${filters.from ? auditDateTime(filters.from, zone) : 'Any start'} – ${filters.to ? auditDateTime(filters.to, zone) : 'Any end'} (${zone})`
            : ''}
        </p>
        <div className="flex gap-2">
          <Button size="sm" onClick={onRefresh}>
            Refresh
          </Button>
          <Menu>
            <MenuTrigger
              render={<Button size="sm" />}
              disabled={invalid || badBounds || exportFile.isPending}
            >
              Export
            </MenuTrigger>
            <MenuContent>
              {(['csv', 'jsonl'] as const).map((format) => (
                <MenuItem
                  key={format}
                  onClick={() => {
                    exportFile.mutate(format, {
                      onSuccess: ({ blob, filename }) => {
                        downloadBlob(blob, filename);
                        stepUp.dismiss();
                      },
                      onError: stepUp.handle,
                    });
                  }}
                >
                  {format === 'csv' ? 'CSV' : 'JSON lines'}
                </MenuItem>
              ))}
            </MenuContent>
          </Menu>
        </div>
      </div>
      {stepUp.prompt}
      {exportFile.isPending && (
        <p role="status" className="text-sm text-fg-2">
          Preparing export…
        </p>
      )}
      {exportFile.isError && !isStepUpRequired(exportFile.error) && (
        <p role="alert" className="text-sm text-bad-ink">
          {auditExportErrorMessage(exportFile.error)}
        </p>
      )}
      {badBounds ? (
        <p role="alert" className="text-sm text-bad-ink">
          From must be before To.
        </p>
      ) : query.isPending ? (
        <LoadingState label="Loading audit entries" />
      ) : query.isError ? (
        <ErrorState title="Couldn't load audit entries" onRetry={onRefresh} />
      ) : !rows.length ? (
        <EmptyState title="No audit entries match these filters">
          Try a wider time range or fewer filters.
        </EmptyState>
      ) : (
        <div className="overflow-x-auto rounded-md border border-line bg-surface">
          <table className="w-full min-w-[48rem] border-collapse text-left text-md">
            <caption className="sr-only">Audit entries</caption>
            <thead>
              <tr className="border-b border-line text-sm text-fg-3">
                {['Time', 'Actor', 'Action', 'Subject', 'Outcome', 'Category'].map((column) => (
                  <th
                    key={column}
                    scope="col"
                    className="px-2.5 py-1.5 font-medium whitespace-nowrap"
                  >
                    {column}
                  </th>
                ))}
              </tr>
            </thead>
            <tbody>
              {rows.map((entry) => (
                <tr
                  key={entry.id}
                  tabIndex={0}
                  className="cursor-pointer border-b border-line last:border-0 hover:bg-hover focus-visible:bg-hover focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-accent"
                  onClick={(event) => {
                    if (!(event.target instanceof Element) || !event.target.closest('a,button'))
                      onOpen(entry.id, event.currentTarget);
                  }}
                  onKeyDown={(event) => {
                    if (event.key === 'Enter' && event.target === event.currentTarget) {
                      event.preventDefault();
                      onOpen(entry.id, event.currentTarget);
                    }
                  }}
                >
                  <td className="px-2.5 py-2 text-sm whitespace-nowrap text-fg-2">
                    <time dateTime={entry.occurred_at}>
                      {auditDateTime(entry.occurred_at, zone)}
                    </time>
                  </td>
                  <td className="px-2.5 py-2">
                    <AuditActor entry={entry} />
                  </td>
                  <td className="px-2.5 py-2">
                    <button
                      type="button"
                      className="rounded-sm text-left font-medium focus-visible:outline-2 focus-visible:outline-accent"
                      onClick={(event) => {
                        onOpen(entry.id, event.currentTarget);
                      }}
                    >
                      {entry.action}
                    </button>
                  </td>
                  <td className="px-2.5 py-2">
                    <AuditSubject value={entry.subject_ref} />
                  </td>
                  <td className="px-2.5 py-2">
                    <Outcome value={entry.outcome} />
                  </td>
                  <td className="px-2.5 py-2 text-sm whitespace-nowrap text-fg-2">
                    {categoryLabels[entry.category] ?? entry.category}
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      )}
      {query.hasNextPage && (
        <div className="flex justify-end">
          <Button
            size="sm"
            disabled={query.isFetchingNextPage}
            onClick={() => {
              void query.fetchNextPage();
            }}
          >
            {query.isFetchingNextPage ? 'Loading…' : 'Load more'}
          </Button>
        </div>
      )}
    </>
  );
}
