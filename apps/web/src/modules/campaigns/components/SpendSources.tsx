import { Button, cn, Icon } from '@wrapt/ui';
import type { UseQueryResult } from '@tanstack/react-query';
import { Info, Lock } from 'lucide-react';
import { formatMoney } from '../model';
import { overlapNotice, spendSourceRows } from '../import-model';
import type { CampaignImport, ImportOverlap, SpendSummary } from '../types';
import { TablePanel, TD, TH } from './ListParts';
import { keptKey, useStoredFlag } from './useAdSources';

const NUM = 'text-right whitespace-nowrap tabular-nums';
const DASH = <span className="text-fg-3">–</span>;
const count = (n: number): string => n.toLocaleString('en-US');

/** One hand entry that falls on an imported day: keep both (this browser), or remove the entry. */
function OverlapNotice({
  campaign,
  overlap,
  name,
  editable,
  removing,
  onRemove,
}: {
  campaign: string;
  overlap: ImportOverlap;
  name: (platform: string) => string;
  editable: boolean;
  removing: boolean;
  onRemove: (entryId: string) => void;
}) {
  const [kept, setKept] = useStoredFlag(keptKey(campaign, overlap.entry_id));
  if (kept) return null;
  return (
    <li className="flex flex-wrap items-center gap-2 rounded-md border border-warn px-2.5 py-2 text-[12.5px]">
      <Icon icon={Info} size={14} className="flex-none" />
      <span className="min-w-0 flex-1">{overlapNotice(overlap, name)}</span>
      <Button
        size="sm"
        onClick={() => {
          setKept(true);
        }}
      >
        Keep both
      </Button>
      {editable ? (
        <Button
          size="sm"
          disabled={removing}
          onClick={() => {
            onRemove(overlap.entry_id);
          }}
        >
          Remove the manual entry
        </Button>
      ) : null}
    </li>
  );
}

/**
 * "Spend by source" (mockup `cpSpendPanel`): manual entries and one row per imported platform,
 * each with "imported through", a stale note and the pending-restatements notice, then the
 * overlap notices. Shown only while the "Show ad sources" switch is on.
 */
export function SpendSources({
  campaign,
  spend,
  summary,
  name,
  editable,
  removing,
  onRemove,
}: {
  campaign: string;
  spend: SpendSummary;
  summary: UseQueryResult<CampaignImport>;
  name: (platform: string) => string;
  editable: boolean;
  removing: boolean;
  onRemove: (entryId: string) => void;
}) {
  const data = summary.data;
  if (summary.isPending) {
    return (
      <p role="status" className="text-[12.5px] text-fg-3">
        Loading ad sources…
      </p>
    );
  }
  if (summary.isError || data === undefined) {
    return (
      <div role="alert" className="flex flex-col items-start gap-2 text-[12.5px] text-bad-ink">
        Could not load the ad sources.
        <Button
          size="sm"
          onClick={() => {
            void summary.refetch();
          }}
        >
          Try again
        </Button>
      </div>
    );
  }
  if (data.sources.length === 0) {
    return <p className="text-[12.5px] text-fg-3">Nothing imported.</p>;
  }
  const rows = spendSourceRows(spend, data, name);
  return (
    <div className="flex flex-col gap-2">
      {data.overlaps.length > 0 ? (
        <ul aria-label="Overlapping hand entries" className="m-0 flex list-none flex-col gap-2 p-0">
          {data.overlaps.map((overlap) => (
            <OverlapNotice
              key={overlap.entry_id}
              campaign={campaign}
              overlap={overlap}
              name={name}
              editable={editable}
              removing={removing}
              onRemove={onRemove}
            />
          ))}
        </ul>
      ) : null}
      <TablePanel>
        <table aria-label="Spend by source" className="w-full border-collapse text-[12.5px]">
          <thead>
            <tr>
              <th className={TH}>Source</th>
              <th className={cn(TH, 'text-right')}>Spend</th>
              <th className={cn(TH, 'text-right')}>Impressions</th>
              <th className={cn(TH, 'text-right')}>Clicks</th>
              <th className={TH}>Imported through</th>
            </tr>
          </thead>
          <tbody>
            {rows.map((row) => (
              <tr key={row.key} className="group/row">
                <td className={TD}>
                  {row.label}
                  {row.objects === null ? null : (
                    <span className="text-fg-3">
                      {' '}
                      · {String(row.objects)} ad {row.objects === 1 ? 'campaign' : 'campaigns'}
                    </span>
                  )}
                  {row.manual ? null : (
                    <div className="flex items-center gap-1 text-[11.5px] text-fg-3">
                      <Icon icon={Lock} size={12} />
                      Imported rows are read-only
                    </div>
                  )}
                </td>
                <td className={cn(TD, NUM)}>
                  {row.spend === undefined ? DASH : formatMoney(row.spend)}
                </td>
                <td className={cn(TD, NUM)}>
                  {row.impressions === null ? DASH : count(row.impressions)}
                </td>
                <td className={cn(TD, NUM)}>{row.clicks === null ? DASH : count(row.clicks)}</td>
                <td className={TD}>
                  {row.manual ? (
                    <span className="text-fg-3">Entered by hand</span>
                  ) : (
                    <>
                      {row.through ?? 'Not yet imported'}
                      {row.stale === null ? null : (
                        <div className="text-[11.5px] text-warn-ink">{row.stale}</div>
                      )}
                      {row.restatements === null ? null : (
                        <div className="text-[11.5px] text-warn-ink">{row.restatements}</div>
                      )}
                    </>
                  )}
                </td>
              </tr>
            ))}
          </tbody>
        </table>
      </TablePanel>
      <p className="flex items-start gap-1.5 text-[12.5px] text-fg-3">
        <Icon icon={Info} size={14} className="mt-0.5 flex-none" />A day not imported yet is not
        zero: the date above is the last day read from each platform.
      </p>
    </div>
  );
}
