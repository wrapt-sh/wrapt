import { useQuery } from '@tanstack/react-query';
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue, cn } from '@wrapt/ui';
import { useMemo, type ReactNode } from 'react';
import { useCurrentUser } from '@/shell/sdk';
import { dashboardsQuery, insightsQuery } from '../api';
import type { ProductSearch } from '../search-params';
import type { Dashboard, DashboardList, InsightKind, SavedInsight } from '../types';

/**
 * The dashboard a tab shows: the one `?dashboard=` names, or without it the configured default
 * (`default_slug` of the list, the setting `product.default_dashboard`), or else the first one.
 */
export function pickDashboard(
  list: DashboardList | undefined,
  requested: string | undefined,
): Dashboard | undefined {
  const items = list?.items;
  return (
    items?.find((d) => d.slug === (requested ?? list?.default_slug)) ??
    (requested === undefined ? items?.[0] : undefined)
  );
}

export interface InsightSelection {
  status: 'loading' | 'error' | 'ready';
  dashboard: Dashboard | undefined;
  /** The insights of the kind on the dashboard, in card order (plus the one `?insight=` names). */
  insights: SavedInsight[];
  /** The one the screen shows. */
  selected: SavedInsight | undefined;
  /** `?insight=` names something that is not there. */
  missing: boolean;
}

/**
 * The insight a tab shows: `?insight=` when it exists and has the tab's kind, else the dashboard's
 * first insight of that kind (D11).
 */
export function useInsightSelection(kind: InsightKind, search: ProductSearch): InsightSelection {
  const dashboards = useQuery(dashboardsQuery());
  const all = useQuery(insightsQuery());
  const list = dashboards.data;
  const dashboard = useMemo(() => pickDashboard(list, search.dashboard), [list, search.dashboard]);
  const saved = all.data?.items;
  const insights = useMemo(() => {
    const byId = new Map((saved ?? []).map((i) => [i.id, i]));
    const onBoard = (dashboard?.cards ?? []).flatMap((c) => {
      const found = c.kind === 'insight' ? byId.get(c.insight_id) : undefined;
      return found?.kind === kind ? [found] : [];
    });
    const named = search.insight ? byId.get(search.insight) : undefined;
    return named?.kind === kind && !onBoard.some((i) => i.id === named.id)
      ? [...onBoard, named]
      : onBoard;
  }, [saved, dashboard, kind, search.insight]);

  const requested = search.insight ? insights.find((i) => i.id === search.insight) : undefined;
  const status =
    dashboards.isError || all.isError
      ? 'error'
      : dashboards.isPending || all.isPending
        ? 'loading'
        : 'ready';
  return {
    status,
    dashboard,
    insights,
    selected: requested ?? (search.insight ? undefined : insights[0]),
    missing: status === 'ready' && search.insight !== undefined && requested === undefined,
  };
}

/** Whether the viewer may change the insight: its owner, or an admin. */
export function useCanEdit(insight: SavedInsight | undefined): boolean {
  const user = useCurrentUser();
  return insight !== undefined && (user.role === 'admin' || insight.owner_id === user.id);
}

/** A labelled form field with its error under it. */
export function Field({
  label,
  id,
  error,
  hint,
  className,
  children,
}: {
  label: string;
  id: string;
  error?: string | undefined;
  hint?: string;
  className?: string;
  children: ReactNode;
}) {
  return (
    <div className={cn('flex min-w-0 flex-col gap-[5px]', className)}>
      <label htmlFor={id} className="text-sm font-medium text-fg-2">
        {label}
      </label>
      {children}
      {hint && !error ? <p className="text-xs text-fg-3">{hint}</p> : null}
      {error ? (
        <p id={`${id}-error`} role="alert" className="text-xs text-bad-ink">
          {error}
        </p>
      ) : null}
    </div>
  );
}

/** A select over `{ value, label }` options with an accessible name. */
export function Choice<V extends string>({
  label,
  value,
  options,
  onChange,
  invalid,
  className,
}: {
  label: string;
  value: V;
  options: readonly { value: V; label: string }[];
  onChange: (value: V) => void;
  invalid?: boolean;
  className?: string;
}) {
  return (
    <Select
      items={options}
      value={value}
      onValueChange={(next) => {
        if (next !== null) onChange(next);
      }}
    >
      <SelectTrigger aria-label={label} aria-invalid={invalid} className={cn('w-full', className)}>
        <SelectValue />
      </SelectTrigger>
      <SelectContent>
        {options.map((o) => (
          <SelectItem key={o.value} value={o.value}>
            {o.label}
          </SelectItem>
        ))}
      </SelectContent>
    </Select>
  );
}

/** The view bar's insight picker, shown only when the dashboard has more than one (D11). */
export function InsightPicker({
  label,
  insights,
  selected,
  onChange,
}: {
  label: string;
  insights: readonly SavedInsight[];
  selected: SavedInsight;
  onChange: (id: string) => void;
}) {
  if (insights.length < 2) return null;
  return (
    <Choice
      label={label}
      value={selected.id}
      options={insights.map((i) => ({ value: i.id, label: i.name }))}
      onChange={onChange}
      className="h-7 w-auto min-w-40"
    />
  );
}
