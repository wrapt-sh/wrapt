import { Button, Icon, cn } from '@wrapt/ui';
import { useQuery } from '@tanstack/react-query';
import { Download } from 'lucide-react';
import type { ReactNode } from 'react';
import { downloadBlob } from '@/shell/sdk';
import { liveQuery } from '../api';
import {
  consentLine,
  countDelta,
  countryName,
  csvName,
  fmtN,
  pct,
  previousLabel,
  rateDelta,
  sharePct,
  toCsv,
  type Delta,
  type Overview,
  type ReportState,
} from '../report';
import { CountryNote } from './CountrySource';
import { Panel, TD, TH } from './parts';
import { VisitorsChart } from './VisitorsChart';

const TONE: Record<Delta['tone'], string> = {
  good: 'text-good-ink',
  bad: 'text-bad-ink',
  muted: 'text-fg-2',
};

/** The mockup's `.stat`: label, value and delta in a column, a line between tiles. */
export function Tile({
  label,
  note,
  noteTitle,
  value,
  valueTitle,
  children,
}: {
  label: string;
  note?: string;
  noteTitle?: string;
  value: ReactNode;
  valueTitle?: string;
  children?: ReactNode;
}) {
  return (
    <div
      role="group"
      aria-label={label}
      className="flex min-w-0 flex-col gap-0.5 border-l border-line px-4 pt-[13px] pb-3 first:border-l-0 max-[760px]:border-t max-[760px]:border-l-0 max-[760px]:first:border-t-0"
    >
      <span className="text-[12px] text-fg-2">
        {label}
        {note ? (
          <span title={noteTitle} className="ml-1.5 text-fg-3">
            {note}
          </span>
        ) : null}
      </span>
      <span
        title={valueTitle}
        className="text-[22px] leading-[1.25] font-semibold tracking-[-0.02em]"
      >
        {value}
      </span>
      {children}
    </div>
  );
}

function DeltaText({ delta }: { delta: Delta }) {
  return (
    <span data-tone={delta.tone} className={cn('text-[12px]', TONE[delta.tone])}>
      {delta.text}
    </span>
  );
}

/** A bar list row (the mockup's `.bar`): label, value, and a track filled in proportion to `fill`. */
function BarRow({ label, value, fill }: { label: ReactNode; value: string; fill: number }) {
  return (
    <div className="grid grid-cols-[minmax(0,1fr)_auto] items-center gap-x-2.5 gap-y-[3px] text-[12.5px]">
      <span className="truncate">{label}</span>
      <span className="text-fg-2 tabular-nums">{value}</span>
      <div className="col-span-full h-1.5 overflow-hidden rounded-[3px] bg-sunken">
        <div
          className="h-full rounded-r-[3px] bg-s1"
          style={{ width: `${String(Math.max(0, Math.min(100, fill)))}%` }}
        />
      </div>
    </div>
  );
}

function CsvButton({ table, onClick }: { table: string; onClick: () => void }) {
  return (
    <Button
      size="icon-sm"
      variant="ghost"
      className="-my-1 -mr-1"
      aria-label={`Download ${table} as CSV`}
      title={`Download ${table} as CSV`}
      onClick={onClick}
    >
      <Icon icon={Download} size={14} />
    </Button>
  );
}

/**
 * The Overview with data (mockup `vWeb`, DT5b B5): five tiles, the line chart and the Sources, Top
 * pages and Countries panels. A Countries row adds a country filter; Sources and Top pages rows
 * have no filter action because C3's web kinds cannot filter by channel or path.
 */
export function OverviewReport({
  property,
  namespace,
  state,
  data,
  onFilter,
}: {
  property: string;
  /** The property's identity namespace, for the chart's annotation markers. */
  namespace?: string | undefined;
  state: ReportState;
  data: Overview;
  onFilter: (item: string) => void;
}) {
  const live = useQuery(liveQuery(property));
  const label = previousLabel(state, data.range.days);
  const { tiles } = data;
  const visitorsDelta = countDelta(tiles.visitors.value, tiles.visitors.previous, label);
  const consent = consentLine(data);
  const download = (table: string, header: string[], rows: string[][]): void => {
    const csv = toCsv(header, rows, data.filters);
    downloadBlob(
      new Blob([csv], { type: 'text/csv;charset=utf-8' }),
      csvName(table.toLowerCase().replace(/ /g, '-'), property, data.filters),
    );
  };
  const topChannel = data.channels[0]?.visitors ?? 1;
  const topCountry = data.countries[0]?.visitors ?? 1;
  const mixTitle = data.consent_mix
    .map((c) => `${sharePct(c.share)} ${c.state.replace('_', ' ')}`)
    .join(', ');
  const cookieless = tiles.visitors_estimate.cookieless_share;
  return (
    <>
      <div className="grid grid-cols-[repeat(auto-fit,minmax(170px,1fr))] rounded-lg border border-line bg-surface shadow-sm">
        <Tile
          label="Visitors"
          {...(tiles.visitors_estimate.estimate
            ? {
                note: 'includes estimate',
                noteTitle:
                  cookieless == null
                    ? 'Visitors without a cookie are estimated.'
                    : `${sharePct(cookieless)} of visitors have no cookie, so the count is an estimate.`,
              }
            : {})}
          value={fmtN(tiles.visitors.value)}
          {...(mixTitle ? { valueTitle: `Consent: ${mixTitle}` } : {})}
        >
          <DeltaText delta={visitorsDelta} />
        </Tile>
        <Tile label="Sessions" value={fmtN(tiles.sessions.value)}>
          <DeltaText delta={countDelta(tiles.sessions.value, tiles.sessions.previous, label)} />
        </Tile>
        <Tile label="Signups" value={fmtN(tiles.signups.value)}>
          <DeltaText delta={countDelta(tiles.signups.value, tiles.signups.previous, label)} />
        </Tile>
        <Tile
          label="Signup rate"
          value={tiles.signup_rate.value == null ? '–' : pct(tiles.signup_rate.value, 2)}
        >
          <DeltaText
            delta={rateDelta(tiles.signup_rate.value, tiles.signup_rate.previous, label)}
          />
        </Tile>
        <Tile label="On the site now" value={live.data ? fmtN(live.data.now) : '–'}>
          <span className="text-[12px] text-fg-2">
            {live.data?.top_page ? (
              <>
                <span className="mr-[5px] inline-block size-[7px] rounded-full bg-good" />
                {`${fmtN(live.data.top_page.visitors)} on ${live.data.top_page.path}`}
              </>
            ) : live.data ? (
              'No visitors right now'
            ) : (
              ' '
            )}
          </span>
        </Tile>
      </div>
      {consent ? (
        <div role="group" aria-label="Consent and bots" className="-mt-2 text-[12px] text-fg-3">
          {consent}
        </div>
      ) : null}
      <VisitorsChart
        namespace={namespace}
        range={data.range}
        days={data.series.map((d) => ({ iso: d.day, visitors: d.visitors, signups: d.signups }))}
      />
      <div className="grid grid-cols-3 gap-4 max-[1100px]:grid-cols-2 max-[760px]:grid-cols-1">
        <Panel
          title="Sources"
          actions={
            <CsvButton
              table="Sources"
              onClick={() => {
                download(
                  'Sources',
                  ['Source', 'Visitors', 'Share'],
                  data.channels.map((c) => [
                    c.value,
                    String(c.visitors),
                    String(+(c.share * 100).toFixed(1)),
                  ]),
                );
              }}
            />
          }
        >
          <div className="flex flex-col gap-[7px]">
            {data.channels.map((c) => (
              <BarRow
                key={c.value}
                label={c.value}
                value={`${fmtN(c.visitors)} · ${sharePct(c.share)}`}
                fill={(c.visitors / topChannel) * 100}
              />
            ))}
          </div>
        </Panel>
        <Panel
          title="Top pages"
          actions={
            <CsvButton
              table="Top pages"
              onClick={() => {
                download(
                  'Top pages',
                  ['Page', 'Views %', 'Bounce %'],
                  data.pages.map((p) => [
                    p.path,
                    String(+(p.share * 100).toFixed(1)),
                    p.bounce_rate == null ? '' : String(+(p.bounce_rate * 100).toFixed(1)),
                  ]),
                );
              }}
            />
          }
        >
          <div className="overflow-x-auto">
            <table className="w-full border-collapse text-[12.5px]">
              <thead>
                <tr>
                  <th className={TH}>Page</th>
                  <th className={`${TH} text-right`}>Views</th>
                  <th className={`${TH} text-right`}>Bounce</th>
                </tr>
              </thead>
              <tbody>
                {data.pages.map((p) => (
                  <tr key={p.path} className="group/row">
                    <td className={`${TD} font-mono text-[12px]`}>{p.path}</td>
                    <td className={`${TD} text-right tabular-nums`}>{sharePct(p.share)}</td>
                    <td className={`${TD} text-right tabular-nums`}>
                      {p.bounce_rate == null ? '–' : sharePct(p.bounce_rate)}
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        </Panel>
        <Panel
          title="Countries"
          actions={
            <CsvButton
              table="Countries"
              onClick={() => {
                download(
                  'Countries',
                  ['Country', 'Visitors', 'Share'],
                  data.countries.map((c) => [
                    countryName(c.value),
                    String(c.visitors),
                    String(+(c.share * 100).toFixed(1)),
                  ]),
                );
              }}
            />
          }
        >
          <div className="flex flex-col gap-[7px]">
            {data.countries.map((c) => {
              const name = countryName(c.value);
              return (
                <BarRow
                  key={c.value}
                  label={
                    c.value === '(none)' ? (
                      name
                    ) : (
                      <button
                        type="button"
                        aria-label={`Filter by ${name}`}
                        title={`Filter by ${name}`}
                        className="cursor-pointer text-left hover:text-accent-ink hover:underline"
                        onClick={() => {
                          onFilter(`country:eq:${c.value}`);
                        }}
                      >
                        {name}
                      </button>
                    )
                  }
                  value={sharePct(c.share)}
                  fill={(c.visitors / topCountry) * 100}
                />
              );
            })}
          </div>
          <CountryNote />
        </Panel>
      </div>
    </>
  );
}
