import { toApiError } from '@wrapt/api-client/query';
import { Button } from '@wrapt/ui';
import { keepPreviousData, useQuery } from '@tanstack/react-query';
import { useState } from 'react';
import { useShortcut, useShortcutScope } from '@/shell/sdk';
import { overviewQuery } from '../api';
import { MAX_FILTERS, type ReportState } from '../report';
import type { WebProperty } from '../types';
import { EmptyOverview } from './EmptyOverview';
import { FilterBar, FilterPicker } from './FilterBar';
import { OverviewReport } from './OverviewReport';

/** The sentences of a failed report: the problem's own messages (a 422 names the filter). */
function problemText(error: unknown): string {
  const api = toApiError(error);
  const messages = (api.problem?.errors ?? []).map((e) => e.message ?? e.code);
  if (messages.length > 0) return messages.join(' ');
  return api.kind === 'validation' ? api.message : 'The Overview could not be loaded.';
}

/**
 * The Overview of a property (DT5b B5): the filter row, then the report when the property has
 * data, else the empty state of PRD-06 section 6. A report that fails (a 422 for a filter C3
 * cannot apply) shows the message inline and keeps the chips, so the filter can be removed.
 */
export function Overview({
  property,
  admin,
  state,
  onState,
}: {
  property: WebProperty;
  admin: boolean;
  state: ReportState;
  onState: (next: ReportState) => void;
}) {
  const report = useQuery({
    ...overviewQuery(property.slug, state),
    placeholderData: keepPreviousData,
  });
  const [picking, setPicking] = useState(false);
  useShortcutScope('list:web');
  useShortcut({
    id: 'web.filter',
    keys: '/',
    scope: 'list:web',
    group: 'Web',
    label: 'Add filter',
    run: () => {
      setPicking(true);
    },
  });
  const add = (item: string): void => {
    setPicking(false);
    if (state.filters.includes(item) || state.filters.length >= MAX_FILTERS) return;
    onState({ ...state, filters: [...state.filters, item] });
  };

  const data = report.data;
  if (data && !data.has_data && state.filters.length === 0)
    return <EmptyOverview property={property} admin={admin} />;
  return (
    <div className="grid gap-4">
      <FilterBar
        filters={state.filters}
        compare={state.compare}
        onRemove={(item) => {
          onState({ ...state, filters: state.filters.filter((f) => f !== item) });
        }}
        onAdd={() => {
          setPicking(true);
        }}
        onToggleCompare={() => {
          onState({ ...state, compare: state.compare === 'none' ? 'previous' : 'none' });
        }}
      />
      <FilterPicker
        open={picking}
        onClose={() => {
          setPicking(false);
        }}
        onAdd={add}
      />
      {report.isPending ? (
        <p role="status" className="text-fg-3">
          Loading
        </p>
      ) : report.isError ? (
        <div role="alert" className="flex items-center gap-3 text-bad-ink">
          <span>{problemText(report.error)}</span>
          <Button
            size="sm"
            onClick={() => {
              void report.refetch();
            }}
          >
            Retry
          </Button>
        </div>
      ) : data ? (
        data.has_data ? (
          <OverviewReport
            property={property.slug}
            namespace={property.namespace}
            state={state}
            data={data}
            onFilter={add}
          />
        ) : (
          <p className="text-fg-2">No visitors match these filters in this range.</p>
        )
      ) : null}
    </div>
  );
}
