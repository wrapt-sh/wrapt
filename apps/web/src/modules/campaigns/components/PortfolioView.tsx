import { toApiError } from '@wrapt/api-client/query';
import { Button, cn, Icon, Pill } from '@wrapt/ui';
import { useQuery } from '@tanstack/react-query';
import { Info } from 'lucide-react';
import { useCurrentUser } from '@/shell/sdk';
import { portfolioQuery } from '../api';
import { rangeFiltersOf, unsupportedFilterNote } from '../calendar-model';
import { useSearchPatch } from '../hooks/useSearchPatch';
import {
  campaignCountText,
  leadBars,
  rowFigures,
  tilesOf,
  verdictLabel,
  type RowFigures,
} from '../portfolio-model';
import { TYPE_COLOR } from '../model';
import { rangeOf, type CampaignsSearch } from '../search-params';
import type { PortfolioRow } from '../types';
import { AdSpendBand } from './AdSpendBand';
import { StatusPill, TypeChip } from './CampaignParts';
import { SELECT_CLASS } from './ListControls';
import { TablePanel, TD, TH } from './ListParts';

/**
 * The goal bar of the mockup's `cpMeter`: a track with an accent fill. Unlike the usage meter it
 * never turns yellow or red, because a goal past 100% is a success, not a warning.
 */
function GoalBar({ percent }: { percent: number }) {
  return (
    <div
      role="meter"
      aria-label="Goal attainment"
      aria-valuemin={0}
      aria-valuemax={100}
      aria-valuenow={percent}
      className="h-1.25 overflow-hidden rounded-xs bg-sunken shadow-[inset_0_0_0_1px_var(--line)]"
    >
      <i
        aria-hidden="true"
        style={{ width: `${String(percent)}%` }}
        className="block h-full rounded-r-xs bg-s1"
      />
    </div>
  );
}

const NUM = 'text-right whitespace-nowrap tabular-nums';

function AttainmentCell({ figures }: { figures: RowFigures }) {
  return (
    <td className={cn(TD, 'min-w-[150px]')}>
      {figures.attainmentPercent === null ? (
        <span className="text-fg-3">{figures.attainment}</span>
      ) : (
        <>
          <GoalBar percent={figures.attainmentPercent} />
          <span className="text-[11.5px] text-fg-3">{figures.attainment}</span>
        </>
      )}
    </td>
  );
}

function CampaignRow({ row, onOpen }: { row: PortfolioRow; onOpen: (key: string) => void }) {
  const figures = rowFigures(row.figures);
  const decision = verdictLabel(row.verdict);
  return (
    <tr
      data-campaign={row.key}
      tabIndex={0}
      aria-label={`${row.key} ${row.name}`}
      className="group/row cursor-pointer outline-offset-[-2px] hover:[&>td]:bg-hover focus-visible:outline-2 focus-visible:outline-accent"
      onClick={() => {
        onOpen(row.key);
      }}
      onKeyDown={(event) => {
        if (event.target !== event.currentTarget) return;
        if (event.key === 'Enter' || event.key === ' ') {
          event.preventDefault();
          onOpen(row.key);
        }
      }}
    >
      <td className={TD}>
        <span className="font-mono text-fg-3">{row.key}</span> {row.name}
      </td>
      <td className={TD}>
        <StatusPill status={row.status} />
      </td>
      <td className={cn(TD, NUM)}>{figures.spend}</td>
      <td className={cn(TD, NUM)}>{figures.leads}</td>
      <td className={cn(TD, NUM)}>{figures.costPerLead}</td>
      <td className={cn(TD, NUM)}>{figures.pipeline}</td>
      <AttainmentCell figures={figures} />
      <td className={TD}>
        {decision === null ? (
          <span className="text-fg-3">–</span>
        ) : (
          <Pill variant={row.verdict === 'scale' ? 'ship' : 'neutral'}>{decision}</Pill>
        )}
      </td>
    </tr>
  );
}

/**
 * The Portfolio view (mockup `cpPortfolioTab`, CMP-FR-40): a date range, the six totals, a table
 * of the campaigns active in the range, the same figures by type and the leads by type. Every
 * number comes from the portfolio endpoint for the same filters, so nothing is added up here;
 * the attribution caveat is the server's own text.
 */
export function PortfolioView({
  search,
  onOpen,
}: {
  search: CampaignsSearch;
  onOpen: (key: string) => void;
}) {
  const user = useCurrentUser();
  const patch = useSearchPatch();
  const range = rangeOf(search);
  const query = useQuery(portfolioQuery({ ...range, ...rangeFiltersOf(search, user.id) }));
  const note = unsupportedFilterNote(search, 'portfolio');
  const data = query.data;
  return (
    <div className="flex flex-col gap-4 px-6 pt-4 pb-8">
      <div className="flex flex-wrap items-center gap-2 text-md">
        <span className="text-fg-3">Campaigns active between</span>
        <input
          type="date"
          aria-label="From"
          className={SELECT_CLASS}
          value={range.from ?? ''}
          max={range.to}
          onChange={(event) => {
            patch({ from: event.target.value === '' ? undefined : event.target.value });
          }}
        />
        <span className="text-fg-3">and</span>
        <input
          type="date"
          aria-label="To"
          className={SELECT_CLASS}
          value={range.to ?? ''}
          min={range.from}
          onChange={(event) => {
            patch({ to: event.target.value === '' ? undefined : event.target.value });
          }}
        />
        <span className="flex-1" />
        {data === undefined ? null : (
          <span className="text-fg-3">{campaignCountText(data.rows.length)}</span>
        )}
      </div>
      {note === undefined ? null : (
        <p role="note" className="text-sm text-fg-3">
          {note}
        </p>
      )}
      {query.isPending ? (
        <p role="status" className="text-md text-fg-3">
          Loading the portfolio…
        </p>
      ) : query.isError || data === undefined ? (
        <div role="alert" className="flex flex-col items-start gap-2 text-md">
          <p className="text-bad-ink">
            Could not load the portfolio. {toApiError(query.error).message}
          </p>
          <Button
            size="sm"
            onClick={() => {
              void query.refetch();
            }}
          >
            Try again
          </Button>
        </div>
      ) : (
        <>
          <p className="flex items-start gap-1.5 text-[12.5px] text-fg-3">
            <Icon icon={Info} size={14} className="mt-0.5 flex-none" />
            {data.caveat}
          </p>
          <div className="grid grid-cols-[repeat(auto-fit,minmax(170px,1fr))] rounded-lg border border-line bg-surface">
            {tilesOf(data.totals).map((tile) => (
              <div
                key={tile.label}
                role="group"
                aria-label={tile.label}
                className="flex min-w-0 flex-col gap-0.5 border-l border-line px-4 pt-3 pb-2.5 first:border-l-0"
              >
                <span className="text-[12px] text-fg-2">{tile.label}</span>
                <span className="text-[22px] leading-tight font-semibold tracking-[-0.02em]">
                  {tile.value}
                </span>
                <span className="text-[12px] text-fg-3">{tile.note}</span>
              </div>
            ))}
          </div>
          <TablePanel>
            <table
              aria-label="Portfolio campaigns"
              className="w-full border-collapse text-[12.5px]"
            >
              <thead>
                <tr>
                  <th className={TH}>Campaign</th>
                  <th className={TH}>Status</th>
                  <th className={cn(TH, 'text-right')}>Spend</th>
                  <th className={cn(TH, 'text-right')}>Leads</th>
                  <th className={cn(TH, 'text-right')}>Cost per lead</th>
                  <th className={cn(TH, 'text-right')}>Pipeline</th>
                  <th className={TH}>Goal attainment</th>
                  <th className={TH}>Verdict</th>
                </tr>
              </thead>
              <tbody>
                {data.rows.length === 0 ? (
                  <tr>
                    <td colSpan={8} className="px-2.5 py-6 text-center text-fg-3">
                      No campaigns active in this date range.
                    </td>
                  </tr>
                ) : (
                  data.rows.map((row) => <CampaignRow key={row.key} row={row} onOpen={onOpen} />)
                )}
              </tbody>
            </table>
          </TablePanel>
          <div className="grid gap-4 md:grid-cols-2">
            <section className="min-w-0">
              <TablePanel>
                <h3 className="px-3.5 pt-3 pb-2.5 text-[13px] font-semibold">By type</h3>
                <table aria-label="By type" className="w-full border-collapse text-[12.5px]">
                  <thead>
                    <tr>
                      <th className={TH}>Type</th>
                      <th className={cn(TH, 'text-right')}>Spend</th>
                      <th className={cn(TH, 'text-right')}>Leads</th>
                      <th className={cn(TH, 'text-right')}>CPL</th>
                      <th className={cn(TH, 'text-right')}>Pipeline</th>
                      <th className={cn(TH, 'text-right')}>Attainment</th>
                    </tr>
                  </thead>
                  <tbody>
                    {data.by_type.map((group) => {
                      const f = rowFigures(group.figures);
                      return (
                        <tr key={group.type} className="group/row">
                          <td className={TD}>
                            <span className="inline-flex items-center gap-1.5">
                              <TypeChip type={group.type} />
                              <span className="text-fg-3">{group.figures.campaigns}</span>
                            </span>
                          </td>
                          <td className={cn(TD, NUM)}>{f.spend}</td>
                          <td className={cn(TD, NUM)}>{f.leads}</td>
                          <td className={cn(TD, NUM)}>{f.costPerLead}</td>
                          <td className={cn(TD, NUM)}>{f.pipeline}</td>
                          <td className={cn(TD, NUM)}>{f.attainment}</td>
                        </tr>
                      );
                    })}
                  </tbody>
                </table>
              </TablePanel>
            </section>
            <section className="min-w-0 rounded-lg border border-line bg-surface">
              <h3 className="px-3.5 pt-3 pb-2.5 text-[13px] font-semibold">Leads by type</h3>
              <ul
                aria-label="Leads by type"
                className="m-0 flex list-none flex-col gap-[7px] p-4 pt-1"
              >
                {leadBars(data.by_type).map((bar) => (
                  <li
                    key={bar.type}
                    className="grid grid-cols-[minmax(0,1fr)_auto] items-center gap-x-2.5 gap-y-[3px] text-[12.5px]"
                  >
                    <span className="truncate">{bar.label}</span>
                    <span className="text-fg-2 tabular-nums">{bar.text}</span>
                    <span className="col-span-full h-1.5 overflow-hidden rounded-[3px] bg-sunken">
                      <span
                        data-fill={bar.width}
                        className="block h-full rounded-r-[3px]"
                        style={{ width: `${String(bar.width)}%`, background: TYPE_COLOR[bar.type] }}
                      />
                    </span>
                  </li>
                ))}
              </ul>
            </section>
          </div>
        </>
      )}
      <AdSpendBand />
    </div>
  );
}
