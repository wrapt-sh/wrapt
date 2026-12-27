import { TimeSeriesChart, formatCompact, type TimeSeriesPoint } from '@wrapt/charts';
import { CsvButton } from './CsvButton';
import { toApiError } from '@wrapt/api-client/query';
import {
  Button,
  Dialog,
  DialogBody,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from '@wrapt/ui';
import { useMutation, useQuery } from '@tanstack/react-query';
import { useState, type ReactNode } from 'react';
import { PersonName, Panel, TD, TH, useCurrentUser } from '@/shell/sdk';
import {
  catalogMetricQuery,
  changeMetricStatus,
  invalidateProduct,
  metricSeriesQuery,
  metricUsagesQuery,
  metricVersionsQuery,
} from '../api';
import { graphMin, valueText } from '../format';
import type { Grain, MetricFormat, MetricUsage, MetricView } from '../types';
import { CertifiedBadge, MetricWarnings, StatusTag, versionText } from './metric-parts';
import { ProductFrame } from './ProductFrame';
import { RefChip } from './RefChip';

const WEEKS = 12;
const KEYED = /^[A-Z]{1,4}-\d+/;

const when = (iso: string): string =>
  new Date(iso).toLocaleDateString('en-US', {
    timeZone: 'UTC',
    month: 'short',
    day: 'numeric',
    year: 'numeric',
  });

function Message({ role, children }: { role?: 'alert' | 'status'; children: ReactNode }) {
  return (
    <ProductFrame>
      <p {...(role ? { role } : {})} className={role === 'alert' ? 'text-bad-ink' : 'text-fg-3'}>
        {children}
      </p>
    </ProductFrame>
  );
}

/** `/product/metrics/MET-n`: one catalog metric (PA-FR-24). */
export function MetricPage({ metricKey }: { metricKey: string }) {
  const metric = useQuery(catalogMetricQuery(metricKey));
  if (metric.isPending) return <Message role="status">Loading</Message>;
  if (metric.isError)
    return toApiError(metric.error).status === 404 ? (
      <Message>This metric does not exist.</Message>
    ) : (
      <Message role="alert">The metric could not be loaded.</Message>
    );
  return <Page metric={metric.data} />;
}

const CHANGE_PROBLEM = {
  certify:
    'You cannot certify this metric. The owner and a certifier of its namespace both approve it.',
  deprecate: 'You cannot deprecate this metric.',
} as const;

function Page({ metric }: { metric: MetricView }) {
  const me = useCurrentUser();
  const [confirming, setConfirming] = useState(false);
  const [problem, setProblem] = useState<string>();
  const change = useMutation({
    mutationFn: (action: 'certify' | 'deprecate') => changeMetricStatus(metric, action),
    onSuccess: () => {
      setProblem(undefined);
      setConfirming(false);
    },
    onError: (error, action) => {
      setConfirming(false);
      const api = toApiError(error);
      setProblem(
        api.kind === 'forbidden'
          ? CHANGE_PROBLEM[action]
          : api.kind === 'version_conflict'
            ? 'This metric changed. Reload to see the latest version.'
            : api.kind === 'offline' || api.kind === 'maintenance'
              ? api.message
              : 'The change did not go through. Try again.',
      );
    },
  });
  const canAct = me.role !== 'guest';
  const canCertify = canAct && (metric.status !== 'certified' || metric.pending_version);
  const canDeprecate = canAct && metric.status !== 'deprecated';

  return (
    <ProductFrame namespace={metric.namespace}>
      <div className="grid items-start gap-4 min-[1241px]:grid-cols-[minmax(0,1.5fr)_minmax(0,1fr)]">
        <div className="grid min-w-0 gap-4">
          <section
            aria-label="Definition"
            className="min-w-0 rounded-lg border border-line bg-surface px-3.5 py-3.5"
          >
            <div className="flex items-start gap-3">
              <div className="min-w-0 flex-1">
                <div className="flex items-center gap-2">
                  <h2 className="min-w-0 truncate text-[19px] leading-[1.3] font-semibold tracking-[-0.015em]">
                    {metric.name}
                  </h2>
                  {metric.status === 'certified' ? <CertifiedBadge /> : null}
                </div>
                <p className="mt-1 flex flex-wrap items-center gap-x-2 gap-y-1 text-[12.5px] text-fg-2">
                  <span className="font-mono text-xs">{metric.key}</span>
                  <StatusTag status={metric.status} />
                  <span>{versionText(metric.current_version, metric.certified_version)}</span>
                </p>
              </div>
              {canCertify || canDeprecate ? (
                <div className="flex items-center gap-2">
                  {canCertify ? (
                    <Button
                      size="sm"
                      variant="primary"
                      disabled={change.isPending}
                      onClick={() => {
                        setProblem(undefined);
                        change.mutate('certify');
                      }}
                    >
                      Certify
                    </Button>
                  ) : null}
                  {canDeprecate ? (
                    <Button
                      size="sm"
                      disabled={change.isPending}
                      onClick={() => {
                        setConfirming(true);
                      }}
                    >
                      Deprecate
                    </Button>
                  ) : null}
                </div>
              ) : null}
            </div>
            {problem ? (
              <p
                role="alert"
                className="mt-3 flex flex-wrap items-center gap-2 rounded-sm bg-sunken px-2.5 py-1.5 text-sm text-bad-ink"
              >
                <span>{problem}</span>
                {problem.startsWith('This metric changed') ? (
                  <Button size="sm" onClick={() => void invalidateProduct()}>
                    Reload
                  </Button>
                ) : null}
              </p>
            ) : null}
            <MetricWarnings warnings={metric.warnings} className="mt-3" />
            <p className="mt-3 text-md">{metric.sentence}</p>
            <p className="mt-2 text-[12.5px] text-fg-2">
              {metric.owner_id ? (
                <>
                  Owner <PersonName userId={metric.owner_id} />
                  {' · '}
                </>
              ) : null}
              {metric.namespace} · {metric.source}
              {metric.tags.length > 0 ? ` · ${metric.tags.join(', ')}` : ''}
            </p>
            {metric.certifications.length > 0 ? (
              <ul className="mt-2 flex list-none flex-col gap-0.5 p-0 text-[12.5px] text-fg-2">
                {metric.certifications.map((c) => (
                  <li key={`${c.role}-${c.user_id}-${String(c.version)}`}>
                    Approved v{c.version} as {c.role} by <PersonName userId={c.user_id} /> on{' '}
                    {when(c.at)}
                  </li>
                ))}
              </ul>
            ) : null}
            <section aria-label="YAML" className="mt-3">
              <h4 className="mb-1 text-[11.5px] font-medium text-fg-3">YAML</h4>
              <pre className="m-0 overflow-x-auto rounded-sm bg-sunken px-3 py-2.5 font-mono text-xs">
                {metric.yaml}
              </pre>
            </section>
          </section>
          <Trend metric={metric} />
        </div>
        <div className="grid min-w-0 gap-4">
          <Versions metric={metric} />
          <UsedBy metricKey={metric.key} />
        </div>
      </div>
      <Dialog
        open={confirming}
        onOpenChange={(open) => {
          if (!open) setConfirming(false);
        }}
      >
        <DialogContent>
          <DialogHeader>
            <DialogTitle className="text-[16px]">Deprecate {metric.name}?</DialogTitle>
            <DialogDescription className="text-sm text-fg-3">
              The metric is marked deprecated for everyone.
            </DialogDescription>
          </DialogHeader>
          <DialogBody>
            <></>
          </DialogBody>
          <DialogFooter>
            <Button
              type="button"
              onClick={() => {
                setConfirming(false);
              }}
            >
              Cancel
            </Button>
            <Button
              type="button"
              variant="primary"
              disabled={change.isPending}
              onClick={() => {
                change.mutate('deprecate');
              }}
            >
              Deprecate
            </Button>
          </DialogFooter>
        </DialogContent>
      </Dialog>
    </ProductFrame>
  );
}

function Trend({ metric }: { metric: MetricView }) {
  const grain: Grain = metric.spec.grain ?? 'week';
  const format: MetricFormat = metric.spec.format ?? 'number';
  const series = useQuery(
    metricSeriesQuery(metric.key, { range: { last: `${String(WEEKS)}w` }, grain }),
  );
  const points: TimeSeriesPoint[] = (series.data?.series[0]?.points ?? []).map((p) => ({
    x: p.t,
    y: p.complete ? (p.value ?? null) : null,
  }));
  const values = points.map((p) => p.y).filter((v): v is number => v !== null);
  const failed = series.isError;
  const percent = format === 'percent';
  return (
    <Panel title="Trend" note={`Last ${String(WEEKS)} weeks`}>
      <TimeSeriesChart
        title={metric.name}
        hideTitle
        height={220}
        area
        variant="panel"
        status={failed ? 'error' : series.isPending ? 'loading' : 'ready'}
        series={[{ id: 's0', label: metric.name, slot: 1, data: points }]}
        grain={grain}
        x={{ year: true }}
        yAxisFormat={percent ? (v: number) => `${String(+(v * 100).toFixed(1))}%` : formatCompact}
        y={{ min: graphMin(format, values) }}
        yFormat={(v) => valueText(format, v)}
        onRetry={() => void series.refetch()}
      />
    </Panel>
  );
}

function Versions({ metric }: { metric: MetricView }) {
  const versions = useQuery(metricVersionsQuery(metric.key));
  return (
    <Panel
      title="Versions"
      actions={
        <CsvButton
          name={['metric', metric.key, 'versions']}
          header={['Version', 'Created', 'State']}
          rows={[...(versions.data ?? [])]
            .sort((a, b) => b.version - a.version)
            .map((v) => [
              String(v.version),
              v.created_at,
              v.version === metric.certified_version
                ? 'Certified'
                : v.version === metric.current_version && metric.pending_version
                  ? 'Waiting for approval'
                  : '',
            ])}
        />
      }
    >
      {versions.isError ? (
        <p role="alert" className="py-2 text-bad-ink">
          The versions could not be loaded.
        </p>
      ) : !versions.data ? (
        <p role="status" className="py-2 text-fg-3">
          Loading
        </p>
      ) : (
        <div className="overflow-x-auto">
          <table className="w-full border-collapse text-[12.5px]">
            <thead>
              <tr>
                <th className={TH}>Version</th>
                <th className={TH}>Created</th>
                <th className={TH}>By</th>
                <th className={TH}>State</th>
              </tr>
            </thead>
            <tbody>
              {[...versions.data]
                .sort((a, b) => b.version - a.version)
                .map((v) => (
                  <tr key={v.version} className="group/row">
                    <td className={`${TD} tabular-nums`}>v{v.version}</td>
                    <td className={`${TD} whitespace-nowrap text-fg-2`}>{when(v.created_at)}</td>
                    <td className={`${TD} text-fg-2`}>
                      {v.created_by ? <PersonName userId={v.created_by} /> : '–'}
                    </td>
                    <td className={TD}>
                      {v.version === metric.certified_version ? (
                        <span className="text-fg">Certified</span>
                      ) : v.version === metric.current_version && metric.pending_version ? (
                        <span className="text-fg-2">Waiting for approval</span>
                      ) : null}
                    </td>
                  </tr>
                ))}
            </tbody>
          </table>
        </div>
      )}
    </Panel>
  );
}

function UsedBy({ metricKey }: { metricKey: string }) {
  const usages = useQuery(metricUsagesQuery(metricKey));
  return (
    <Panel title="Used by">
      {usages.isError ? (
        <p role="alert" className="py-2 text-bad-ink">
          The usages could not be loaded.
        </p>
      ) : !usages.data ? (
        <p role="status" className="py-2 text-fg-3">
          Loading
        </p>
      ) : usages.data.items.length === 0 ? (
        <p className="py-2 text-fg-3">Nothing uses this metric yet.</p>
      ) : (
        <>
          <ul className="m-0 flex list-none flex-col gap-2 p-0 text-[12.5px]">
            {usages.data.items.map((u) => (
              <Usage key={`${u.key}-${u.kind}`} usage={u} />
            ))}
          </ul>
          {usages.data.truncated ? (
            <p className="mt-2 text-fg-3">Showing the 200 newest links.</p>
          ) : null}
        </>
      )}
    </Panel>
  );
}

function Usage({ usage: u }: { usage: MetricUsage }) {
  return (
    <li className="flex min-w-0 items-center gap-2">
      {KEYED.test(u.key) ? <RefChip refId={u.key} /> : null}
      <span className="min-w-0 truncate">{u.title}</span>
      <span className="shrink-0 text-fg-3">
        {u.entity_type}
        {u.state ? ` · ${u.state}` : ''}
      </span>
    </li>
  );
}
