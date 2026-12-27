import { Funnel, formatNumber, percent, type FunnelSeries } from '@wrapt/charts';
import {
  Button,
  Menu,
  MenuContent,
  MenuRadioGroup,
  MenuRadioItem,
  MenuTrigger,
  SegmentedControl,
  buttonVariants,
} from '@wrapt/ui';
import { useQuery } from '@tanstack/react-query';
import { useState, type MouseEvent, type ReactNode } from 'react';
import { Panel, TD, TH } from '@/shell/sdk';
import { adHocQuery, catalogDimensionsQuery } from '../api';
import {
  asQuery,
  durationText,
  funnelOf,
  rangeDays,
  stepLabel,
  unitPlural,
  unitSingular,
} from '../insight';
import { isStoreUnavailable } from '../errors';
import type { ProductSearch } from '../search-params';
import type { FunnelQuery, FunnelResultRow, SavedInsight } from '../types';
import { useSetSearch } from '../use-set-search';
import { CsvButton } from './CsvButton';
import { DropoffDrawer } from './DropoffDrawer';
import { FunnelEditDialog } from './FunnelEditDialog';
import { InsightPicker, useCanEdit, useInsightSelection } from './insight-parts';
import { NoDashboard } from './NoDashboard';
import { ProductFrame } from './ProductFrame';
import { StoreUnavailable } from './StoreUnavailable';

const MAX_SPLIT = 4;
const ALL = 'all';
const SPLIT = 'split';

function Message({ role, children }: { role?: 'alert' | 'status'; children: ReactNode }) {
  return (
    <ProductFrame>
      <p {...(role ? { role } : {})} className={role === 'alert' ? 'text-bad-ink' : 'text-fg-3'}>
        {children}
      </p>
    </ProductFrame>
  );
}

/** `/product/funnels`: the funnel insight of the dashboard (mockup `vProduct`, funnels tab). */
export function FunnelsTab({ search }: { search: ProductSearch }) {
  const sel = useInsightSelection('funnel', search);
  if (sel.status === 'loading') return <Message role="status">Loading</Message>;
  if (sel.status === 'error')
    return <Message role="alert">The funnels could not be loaded.</Message>;
  if (sel.missing) return <Message>This funnel does not exist.</Message>;
  if (!sel.dashboard)
    return (
      <ProductFrame>
        <NoDashboard what="Funnels" />
      </ProductFrame>
    );
  if (!sel.selected) return <Message>There is no funnel on this dashboard yet.</Message>;
  return (
    <FunnelView
      insight={sel.selected}
      insights={sel.insights}
      namespace={sel.dashboard.namespace}
      search={search}
    />
  );
}

function FunnelView({
  insight,
  insights,
  namespace,
  search,
}: {
  insight: SavedInsight;
  insights: readonly SavedInsight[];
  namespace: string | undefined;
  search: ProductSearch;
}) {
  const setSearch = useSetSearch();
  const canEdit = useCanEdit(insight);
  const [editing, setEditing] = useState(false);
  const query = funnelOf(insight);
  const dimensions = useQuery(catalogDimensionsQuery());
  const fields = (dimensions.data?.items ?? []).filter(
    (d) => !d.name.includes('*') && d.name !== 'event',
  );
  const split = search.split;
  const result = useQuery({
    ...adHocQuery(asQuery({ ...(query as FunnelQuery), ...(split ? { breakdown: split } : {}) })),
    enabled: query !== undefined,
  });

  if (!query) return <Message>This insight is not a funnel.</Message>;

  const plural = unitPlural(query.unit);
  const controls = (
    <div className="flex items-center gap-2">
      <InsightPicker
        label="Funnel"
        insights={insights}
        selected={insight}
        onChange={(id) => {
          setSearch({ insight: id === insights[0]?.id ? undefined : id });
        }}
      />
      <SegmentedControl
        label="Funnel split"
        value={split ? SPLIT : ALL}
        options={[
          { value: ALL, label: `All ${plural.toLowerCase()}` },
          { value: SPLIT, label: split ? `Split by ${split}` : 'Split by property' },
        ]}
        onValueChange={(v) => {
          setSearch({ split: v === ALL ? undefined : (split ?? fields[0]?.name) });
        }}
      />
      {split ? (
        <Menu>
          <MenuTrigger className={buttonVariants({ size: 'sm' })}>Property: {split}</MenuTrigger>
          <MenuContent>
            <MenuRadioGroup
              value={split}
              onValueChange={(value: string) => {
                setSearch({ split: value });
              }}
            >
              {fields.map((d) => (
                <MenuRadioItem key={d.name} closeOnClick value={d.name}>
                  {d.name}
                </MenuRadioItem>
              ))}
            </MenuRadioGroup>
          </MenuContent>
        </Menu>
      ) : null}
    </div>
  );

  const labels = query.steps.map((s) => stepLabel(s.event));
  const data = result.data?.kind === 'funnel' ? result.data.funnels : undefined;
  const shown: FunnelResultRow[] = (data ?? []).slice(0, split ? MAX_SPLIT : 1);
  const series: FunnelSeries[] = shown.map((f, i) => ({
    id: f.segment || `all-${String(i)}`,
    label: f.segment || `All ${plural.toLowerCase()}`,
    values: labels.map((_, k) => f.steps.find((s) => s.step === k + 1)?.count ?? 0),
  }));
  const days = rangeDays(query.range);
  const title = days === undefined ? insight.name : `${insight.name}, last ${String(days)} days`;
  const note = `Within ${durationText(query.window)} · per ${unitSingular(query.unit)}`;
  const failed = result.isError;
  const loading = !failed && result.isPending;
  const multi = series.length > 1;
  // The Steps table as CSV: raw counts and ratios.
  const csvHeader = [
    'Step',
    ...(multi
      ? series.flatMap((s) => [s.label, `${s.label} step`])
      : [plural, 'From previous', 'From first step']),
  ];
  const ratio = (value: number | undefined, base: number | undefined): string =>
    base ? String((value ?? 0) / base) : '';
  const csvRows = labels.map((label, i) => [
    label,
    ...(multi
      ? series.flatMap((s) => [
          String(s.values[i] ?? 0),
          i ? ratio(s.values[i], s.values[i - 1]) : '',
        ])
      : [
          String(series[0]?.values[i] ?? 0),
          i ? ratio(series[0]?.values[i], series[0]?.values[i - 1]) : '',
          ratio(series[0]?.values[i], series[0]?.values[0]),
        ]),
  ]);
  // A Steps row opens its drop-off list (the mockup's `tr.click`); the last step has none.
  const openRow = (event: MouseEvent<HTMLTableRowElement>, step: number): void => {
    const hit = (event.target as HTMLElement).closest('a, button, [role="button"], input, select');
    if (hit === null || hit.hasAttribute('data-open')) setSearch({ dropoff: step });
  };
  const dropoffStep =
    search.dropoff !== undefined && search.dropoff < labels.length ? search.dropoff : undefined;

  return (
    <ProductFrame namespace={namespace} actions={controls}>
      <div className="grid items-start gap-4 min-[1241px]:grid-cols-[minmax(0,1.7fr)_minmax(0,1fr)]">
        <Panel
          title={title}
          note={note}
          actions={
            <Button
              size="sm"
              onClick={() => {
                setEditing(true);
              }}
            >
              Edit
            </Button>
          }
        >
          <Funnel
            title={insight.name}
            hideTitle
            steps={labels}
            series={series}
            status={failed ? 'error' : loading ? 'loading' : 'ready'}
            onRetry={() => void result.refetch()}
          />
          {failed && isStoreUnavailable(result.error) ? (
            <div className="mt-3">
              <StoreUnavailable what="This funnel" />
            </div>
          ) : null}
        </Panel>
        <Panel
          title="Steps"
          actions={<CsvButton name={['funnel', insight.name]} header={csvHeader} rows={csvRows} />}
        >
          <div className="overflow-x-auto">
            <table className="w-full border-collapse text-[12.5px]">
              <thead>
                <tr>
                  <th className={TH}>Step</th>
                  {multi ? (
                    series.flatMap((s) => [
                      <th key={s.id} className={`${TH} text-right`}>
                        {s.label}
                      </th>,
                      <th key={`${s.id}-step`} className={`${TH} text-right`}>
                        {s.label} step
                      </th>,
                    ])
                  ) : (
                    <>
                      <th className={`${TH} text-right`}>{plural}</th>
                      <th className={`${TH} text-right`}>From previous</th>
                      <th className={`${TH} text-right`}>From first step</th>
                    </>
                  )}
                </tr>
              </thead>
              <tbody>
                {labels.map((label, i) => (
                  <tr
                    key={i}
                    onClick={
                      i < labels.length - 1
                        ? (e) => {
                            openRow(e, i + 1);
                          }
                        : undefined
                    }
                    className={
                      i < labels.length - 1
                        ? 'group/row cursor-pointer hover:[&>td]:bg-hover'
                        : 'group/row'
                    }
                  >
                    <td className={TD}>
                      {i < labels.length - 1 ? (
                        <button
                          type="button"
                          data-open
                          aria-label={`${label}: who dropped off`}
                          className="cursor-pointer rounded-sm text-left hover:underline focus-visible:outline-2 focus-visible:outline-accent"
                        >
                          {label}
                        </button>
                      ) : (
                        label
                      )}
                    </td>
                    {multi
                      ? series.flatMap((s) => [
                          <td key={s.id} className={`${TD} text-right tabular-nums`}>
                            {formatNumber(s.values[i] ?? 0)}
                          </td>,
                          <td key={`${s.id}-step`} className={`${TD} text-right tabular-nums`}>
                            {i ? share(s.values[i], s.values[i - 1]) : '–'}
                          </td>,
                        ])
                      : [
                          <td key="n" className={`${TD} text-right tabular-nums`}>
                            {formatNumber(series[0]?.values[i] ?? 0)}
                          </td>,
                          <td key="p" className={`${TD} text-right tabular-nums`}>
                            {i ? share(series[0]?.values[i], series[0]?.values[i - 1]) : '–'}
                          </td>,
                          <td key="f" className={`${TD} text-right tabular-nums`}>
                            {share(series[0]?.values[i], series[0]?.values[0])}
                          </td>,
                        ]}
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        </Panel>
      </div>
      {dropoffStep !== undefined ? (
        <DropoffDrawer
          query={query}
          step={dropoffStep}
          user={search.user}
          userName={search.uname}
          onUser={(who) => {
            setSearch({ user: who?.id, uname: who?.name || undefined });
          }}
          onClose={() => {
            setSearch({ dropoff: undefined, user: undefined, uname: undefined });
          }}
        />
      ) : null}
      <FunnelEditDialog
        open={editing}
        insight={insight}
        query={query}
        canEdit={canEdit}
        onClose={() => {
          setEditing(false);
        }}
        onSaved={(saved) => {
          setEditing(false);
          if (saved.id !== insight.id) setSearch({ insight: saved.id });
        }}
      />
    </ProductFrame>
  );
}

const share = (value: number | undefined, base: number | undefined): string =>
  base ? percent((value ?? 0) / base, 0) : '–';
