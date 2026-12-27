import { StatusGlyph } from '@wrapt/ui';
import { useEntity, type ChipIconProps, type RefComponentProps } from '@/shell/sdk';
import { moneyOrDash } from './currency-model';
import { formatRange, statusLabel, typeLabel } from './model';
import type { Campaign, CampaignStatus } from './types';

// The light shell slots of the `MC` ref: chip glyph and hover card. The peek is in `peek.tsx`.

/** A status glyph of the task family: draft is dashed, live is half, closed is checked. */
const GLYPH: Readonly<
  Record<CampaignStatus, 'backlog' | 'todo' | 'doing' | 'review' | 'done' | 'canceled'>
> = {
  draft: 'backlog',
  planned: 'todo',
  live: 'doing',
  paused: 'review',
  stopped: 'canceled',
  completed: 'done',
  measuring: 'review',
  closed: 'done',
};

const isStatus = (status: string | null): status is CampaignStatus =>
  status !== null && Object.hasOwn(GLYPH, status);

/** The chip's glyph by the campaign's status; an unknown status reads as a draft. */
export function CampaignChipIcon({ status }: ChipIconProps) {
  const value: CampaignStatus = isStatus(status) ? status : 'draft';
  return <StatusGlyph status={GLYPH[value]} label={statusLabel(value)} size={12} />;
}

/**
 * The full campaign behind a ref, from the entity query. A cached list row is the query's
 * placeholder; the full record replaces it.
 */
export function useCampaign(refId: string): { campaign: Campaign | undefined; failed: boolean } {
  const query = useEntity(refId);
  const campaign = query.isPlaceholderData ? undefined : (query.data as Campaign | undefined);
  return { campaign, failed: query.isError };
}

function Summary({ campaign, peek }: { campaign: Campaign; peek: boolean }) {
  return (
    <article
      aria-label={`Campaign ${campaign.name}`}
      className={peek ? 'flex flex-col gap-3' : 'flex max-w-80 flex-col gap-1.5'}
    >
      <p className="text-md font-medium">{campaign.name}</p>
      <p className="font-mono text-xs text-fg-2">{campaign.key}</p>
      <dl className="grid grid-cols-[auto_1fr] items-center gap-x-4 gap-y-1.5 text-sm">
        <dt className="text-fg-2">Status</dt>
        <dd>
          {statusLabel(campaign.status)} · {typeLabel(campaign.type)}
        </dd>
        <dt className="text-fg-2">Owner</dt>
        <dd>{campaign.owner.name}</dd>
        <dt className="text-fg-2">Dates</dt>
        <dd>{formatRange(campaign.start, campaign.end)}</dd>
        <dt className="text-fg-2">Spend</dt>
        <dd>{moneyOrDash(campaign.spend_total)}</dd>
      </dl>
    </article>
  );
}

/** The hover card: name and key, status and type, owner, dates and spend. */
export function CampaignHoverCard({ refId }: RefComponentProps) {
  const { campaign, failed } = useCampaign(refId);
  if (failed) return <p className="text-sm text-fg-2">Unavailable</p>;
  if (!campaign)
    return (
      <p role="status" className="text-sm text-fg-2">
        Loading campaign…
      </p>
    );
  return <Summary campaign={campaign} peek={false} />;
}
