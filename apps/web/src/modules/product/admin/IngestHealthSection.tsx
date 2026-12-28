import { formatNumber, percent } from '@wrapt/charts';
import { Button } from '@wrapt/ui';
import { useQuery } from '@tanstack/react-query';
import { Link } from '@tanstack/react-router';
import { useState, type ReactNode } from 'react';
import { TD, TH, ViewBarSlot } from '@/shell/sdk';
import { ingestHealthQuery, propertiesQuery } from '../api';
import { isStoreUnavailable } from '../errors';
import { Choice } from '../components/insight-parts';
import { StoreUnavailable } from '../components/StoreUnavailable';
import type { IngestHealth, IngestReasonCount } from '../types';

const WINDOWS = [
  { value: '24', label: 'Last 24 hours' },
  { value: '72', label: 'Last 3 days' },
  { value: '168', label: 'Last 7 days' },
] as const;

/** A mockup `.panel` of an Admin section (`poolBody`): a heading line with a faint note. */
function AdminPanel({
  title,
  note,
  actions,
  children,
}: {
  title: string;
  note?: ReactNode;
  actions?: ReactNode;
  children: ReactNode;
}) {
  return (
    <section aria-label={title} className="min-w-0 rounded-lg border border-line bg-surface">
      <div className="flex flex-wrap items-center gap-2 px-3.5 pt-3 pb-2.5">
        <h2 className="text-base font-semibold">{title}</h2>
        <span className="flex-1" />
        {note ? <span className="text-sm text-fg-3">{note}</span> : null}
        {actions}
      </div>
      <div className="px-3.5 pb-3.5">{children}</div>
    </section>
  );
}

/**
 * Admin > Product analytics: the ingestion health of a namespace (PRD-07 PA-FR-55,
 * `GET /analytics/health`, administrators only): events per second, what the edge refused or
 * dropped and why, registry violations, personal data removed, late events, duplicates and the
 * SDK versions in use. The namespace comes from the app properties. *Set up again* in the view bar
 * opens the first-launch setup with the app's current answers.
 */
export function IngestHealthSection() {
  const properties = useQuery(propertiesQuery());
  const namespaces = [...new Set((properties.data?.items ?? []).map((p) => p.namespace))].sort(
    (a, b) => a.localeCompare(b),
  );
  const [chosen, setChosen] = useState<string>();
  const [hours, setHours] = useState('24');
  const namespace = chosen && namespaces.includes(chosen) ? chosen : namespaces[0];
  return (
    <div className="flex flex-col gap-4">
      <ViewBarSlot placement="end">
        <Button
          size="sm"
          nativeButton={false}
          render={<Link to="/product" search={{ setup: 1 }} />}
        >
          Set up again
        </Button>
      </ViewBarSlot>
      <AdminPanel
        title="Ingestion health"
        actions={
          <span className="flex items-center gap-1.5">
            {namespaces.length > 1 ? (
              <Choice
                label="Namespace"
                value={namespace ?? ''}
                options={namespaces.map((n) => ({ value: n, label: n }))}
                onChange={setChosen}
                className="h-6.5 w-44"
              />
            ) : null}
            <Choice
              label="Window"
              value={hours}
              options={WINDOWS}
              onChange={setHours}
              className="h-6.5 w-36"
            />
          </span>
        }
      >
        {properties.isError ? (
          <p role="alert" className="text-bad-ink">
            The properties could not be loaded.
          </p>
        ) : properties.isPending ? (
          <p role="status" className="text-fg-3">
            Loading
          </p>
        ) : namespace === undefined ? (
          <p className="text-fg-3">No property sends events yet.</p>
        ) : (
          <Health key={`${namespace}|${hours}`} namespace={namespace} hours={Number(hours)} />
        )}
      </AdminPanel>
    </div>
  );
}

function Health({ namespace, hours }: { namespace: string; hours: number }) {
  const query = useQuery(ingestHealthQuery(namespace, hours));
  if (query.isError && isStoreUnavailable(query.error))
    return <StoreUnavailable what="Ingestion health" />;
  if (query.isError)
    return (
      <p role="alert" className="text-bad-ink">
        The ingestion health could not be loaded.
      </p>
    );
  if (query.data === undefined)
    return (
      <p role="status" className="text-fg-3">
        Loading
      </p>
    );
  return <Report health={query.data} />;
}

const rate = (value: number | null | undefined): string =>
  value == null ? '–' : percent(value, value < 0.01 ? 2 : 1);

function Tile({ label, value, note }: { label: string; value: string; note?: string }) {
  return (
    <div
      role="group"
      aria-label={label}
      className="flex min-w-0 flex-col gap-0.5 border-l border-line px-4 pt-[13px] pb-3 first:border-l-0"
    >
      <span className="text-[12px] text-fg-3">{label}</span>
      <span className="text-[19px] font-semibold tabular-nums">{value}</span>
      {note ? <span className="text-[12px] text-fg-3">{note}</span> : null}
    </div>
  );
}

function Report({ health: h }: { health: IngestHealth }) {
  const sum = (rows: readonly IngestReasonCount[]): number =>
    rows.reduce((total, r) => total + r.count, 0);
  return (
    <div className="grid gap-4">
      <div className="grid grid-cols-2 rounded-lg border border-line bg-surface shadow-sm @min-[480px]:grid-cols-4">
        <Tile
          label="Events per second"
          value={h.events_per_second.toLocaleString('en-US', { maximumFractionDigits: 1 })}
        />
        <Tile label="Received" value={formatNumber(h.received)} />
        <Tile label="Accepted" value={formatNumber(h.accepted)} />
        <Tile label="Rate limited" value={formatNumber(h.rate_limited)} />
      </div>
      <div className="grid grid-cols-2 rounded-lg border border-line bg-surface shadow-sm @min-[480px]:grid-cols-4">
        <Tile
          label="Violation rate"
          value={rate(h.violation_rate)}
          note={`${formatNumber(sum(h.violations))} events`}
        />
        <Tile label="Late events" value={formatNumber(h.late_events)} note={rate(h.late_rate)} />
        <Tile
          label="Duplicate rate"
          value={rate(h.duplicate_rate)}
          {...(h.duplicate_day ? { note: h.duplicate_day } : {})}
        />
        <Tile label="Personal data removed" value={formatNumber(sum(h.pii_removals))} />
      </div>
      <div className="grid items-start gap-4 min-[1241px]:grid-cols-2">
        <Reasons title="Rejected" what="Reason" rows={h.rejected} empty="Nothing was rejected." />
        <Reasons title="Dropped" what="Reason" rows={h.dropped} empty="Nothing was dropped." />
        <Reasons
          title="Registry violations"
          what="Rule and property"
          rows={h.violations}
          empty="No event broke its definition."
        />
        <Reasons
          title="Personal data removed"
          what="Kind"
          rows={h.pii_removals}
          empty="No personal data was removed."
        />
      </div>
      <AdminPanel title="SDK versions">
        {h.sdk_versions.length === 0 ? (
          <p className="text-fg-3">No events yet.</p>
        ) : (
          <table className="w-full border-collapse text-[12.5px]">
            <thead>
              <tr>
                <th className={TH}>SDK</th>
                <th className={TH}>Version</th>
                <th className={`${TH} text-right`}>Events</th>
              </tr>
            </thead>
            <tbody>
              {h.sdk_versions.map((v) => (
                <tr key={`${v.lib}@${v.version}`} className="group/row">
                  <td className={TD}>{v.lib}</td>
                  <td className={`${TD} font-mono text-[12px]`}>{v.version}</td>
                  <td className={`${TD} text-right tabular-nums`}>{formatNumber(v.events)}</td>
                </tr>
              ))}
            </tbody>
          </table>
        )}
      </AdminPanel>
    </div>
  );
}

function Reasons({
  title,
  what,
  rows,
  empty,
}: {
  title: string;
  what: string;
  rows: readonly IngestReasonCount[];
  empty: string;
}) {
  return (
    <AdminPanel title={title}>
      {rows.length === 0 ? (
        <p className="text-fg-3">{empty}</p>
      ) : (
        <table className="w-full border-collapse text-[12.5px]">
          <thead>
            <tr>
              <th className={TH}>{what}</th>
              <th className={`${TH} text-right`}>Events</th>
            </tr>
          </thead>
          <tbody>
            {rows.map((r) => (
              <tr key={r.reason} className="group/row">
                <td className={`${TD} font-mono text-[12px]`}>{r.reason}</td>
                <td className={`${TD} text-right tabular-nums`}>{formatNumber(r.count)}</td>
              </tr>
            ))}
          </tbody>
        </table>
      )}
    </AdminPanel>
  );
}
