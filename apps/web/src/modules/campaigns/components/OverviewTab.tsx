import type { Campaign } from '../types';
import { OwnerCell } from './CampaignParts';
import { CoverageNote } from './CoverageNote';
import { DescriptionSection } from './DescriptionSection';
import { FunnelPanel } from './FunnelPanel';
import { GoalPanel } from './GoalPanel';
import { PacingChart } from './PacingChart';
import { SpendPanel } from './SpendPanel';

const TAG =
  'inline-flex h-5 items-center rounded-[5px] bg-sunken px-2 text-[12px] text-fg-2 shadow-[inset_0_0_0_1px_var(--line)]';

/**
 * The Overview tab (mockup `cpOverview`): the goal with progress and pacing, the pacing chart,
 * the funnel with its coverage line, the spend, the description, then audience, channels and the
 * team (the mockup's `kv` block).
 */
export function OverviewTab({ campaign, editable }: { campaign: Campaign; editable: boolean }) {
  return (
    <div className="flex flex-col gap-5">
      <GoalPanel campaign={campaign} />
      <PacingChart campaign={campaign} />
      <div className="flex flex-col gap-2">
        <FunnelPanel campaignKey={campaign.key} campaign={campaign} />
        <CoverageNote campaignKey={campaign.key} />
      </div>
      <SpendPanel campaign={campaign} editable={editable} />
      <section aria-label="Description and details" className="flex flex-col gap-3.5">
        <DescriptionSection campaign={campaign} editable={editable} />
        <dl className="grid grid-cols-[130px_minmax(0,1fr)] items-center gap-x-3.5 gap-y-2 text-[12.5px]">
          <dt className="text-fg-3">Audience</dt>
          <dd>{campaign.audience === '' ? '–' : campaign.audience}</dd>
          <dt className="text-fg-3">Channels</dt>
          <dd className="flex flex-wrap gap-1.5">
            {campaign.channels.length === 0
              ? '–'
              : campaign.channels.map((c) => (
                  <span key={c} className={TAG}>
                    {c}
                  </span>
                ))}
          </dd>
          <dt className="text-fg-3">Team</dt>
          <dd className="flex flex-wrap items-center gap-x-3 gap-y-1">
            {campaign.team.length === 0
              ? '–'
              : campaign.team.map((p) => <OwnerCell key={p.id} owner={p} />)}
          </dd>
        </dl>
      </section>
    </div>
  );
}
