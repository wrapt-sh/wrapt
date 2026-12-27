import { Pill } from '@wrapt/ui';
import { Panel } from '@/shell/sdk';
import { formatCount, reasonWords } from '../measure-model';
import { formatDay } from '../model';
import type { Campaign, Impact } from '../types';

/** The plain-words caveat of CMP-FR-25: a comparison of before and after, not proof of cause. */
export const PREPOST_CAVEAT =
  'This compares before and after; it cannot separate the campaign from other launches or seasonality, so read it as a signal, not proof.';

const signed = (value: number): string => `${value > 0 ? '+' : ''}${formatCount(value)}`;

/**
 * The pre/post impact readout (mockup `cpReadout`, `prepost`): the `Measurement.impact` estimate
 * labelled "pre/post (observational)" with its status, flags and interval, and the caveat. With
 * no impact the panel says why there is none; nothing is drawn from nothing.
 */
export function PrePostPanel({
  campaign,
  impact,
}: {
  campaign: Campaign;
  impact: Impact | null | undefined;
}) {
  const start = campaign.launched_at ?? campaign.start;
  const launched = campaign.launched_at !== null;
  return (
    <Panel
      title="Pre/post impact readout"
      actions={<Pill>{impact?.method ?? 'pre/post (observational)'}</Pill>}
    >
      <div className="flex flex-col gap-2.5">
        {impact ? (
          <>
            <div className="flex flex-wrap items-baseline gap-x-3 gap-y-1">
              <span className="text-[12.5px] text-fg-3">Change</span>
              <span className="text-[18px] font-semibold">
                {impact.estimate === null ? 'No estimate yet' : signed(impact.estimate)}
              </span>
              {impact.ci_low !== null && impact.ci_high !== null ? (
                <span className="text-[12.5px] text-fg-3">
                  95% interval {signed(impact.ci_low)} to {signed(impact.ci_high)}
                </span>
              ) : null}
            </div>
            <div className="flex flex-wrap gap-1.5">
              <Pill>{reasonWords(impact.status.replaceAll('_', ' '))}</Pill>
              {impact.flags.map((flag) => (
                <Pill key={flag}>{reasonWords(flag.replaceAll(':', ': '))}</Pill>
              ))}
            </div>
          </>
        ) : (
          <p className="text-fg-3">
            {launched
              ? 'No pre/post estimate yet: the analytics reading is not available, or the goal has no certified metric to compare.'
              : 'No pre/post estimate: the campaign is not launched, so there is no before and after to compare.'}
          </p>
        )}
        <p className="text-[12.5px] text-fg-3">
          {start
            ? `The campaign start (${formatDay(start)}) is an annotation on the Product Analytics charts. `
            : ''}
          {PREPOST_CAVEAT}
        </p>
      </div>
    </Panel>
  );
}
