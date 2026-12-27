import { Button } from '@wrapt/ui';
import { useQuery } from '@tanstack/react-query';
import { useCurrentUser } from '@/shell/sdk';
import { measurementQuery, readoutsQuery, spendQuery } from '../api';
import { spendTotalOf } from '../currency-model';
import { canClose, dayOf } from '../measure-model';
import type { Campaign } from '../types';
import { HoldoutPanel } from './HoldoutPanel';
import { PrePostPanel } from './PrePostPanel';
import { isAgentUser } from './readout-error';
import { ReadoutWindowPanel } from './ReadoutWindowPanel';
import { VerdictForm, type FormReads } from './VerdictForm';
import { VerdictView } from './VerdictView';

const DECISION_BOX = 'flex flex-col gap-2.5 rounded-md border border-line bg-surface px-4 py-3.5';

/**
 * The Readout tab (mockup `cpReadout`): one panel per window, the verdict (the form when the
 * campaign can be closed, the recorded verdict after), the pre/post panel (observational) and the
 * holdout or A/B panel (causal). `editable` is the page's edit right; an agent user never gets
 * take, waive or close (CM3a answers 403 `campaigns.agent_unsupported`).
 */
export function ReadoutTab({ campaign, editable }: { campaign: Campaign; editable: boolean }) {
  const user = useCurrentUser();
  const agent = isAgentUser(user);
  const readouts = useQuery(readoutsQuery(campaign.key));
  const measurement = useQuery(measurementQuery(campaign.key));
  const closable = !campaign.verdict && canClose(campaign) && !agent;
  const spend = useQuery({ ...spendQuery(campaign.key), enabled: closable });
  const windows = readouts.data ?? [];
  // A failed or pending read is not an empty one: closing waits for both (M2).
  const reads: FormReads = {
    state:
      (measurement.isError && measurement.data === undefined) ||
      (spend.isError && spend.data === undefined)
        ? 'failed'
        : measurement.data === undefined || spend.data === undefined
          ? 'pending'
          : 'ready',
    retry: () => {
      if (measurement.isError) void measurement.refetch();
      if (spend.isError) void spend.refetch();
    },
  };
  const today = dayOf(measurement.data?.as_of ?? new Date().toISOString());

  if (readouts.isPending)
    return (
      <p role="status" className="text-sm text-fg-3">
        Loading the readouts…
      </p>
    );
  if (readouts.isError)
    return (
      <div role="alert" className="flex flex-col items-start gap-2 text-sm text-bad-ink">
        Could not load the readouts.
        <Button
          size="sm"
          onClick={() => {
            void readouts.refetch();
          }}
        >
          Try again
        </Button>
      </div>
    );

  return (
    <div className="flex flex-col gap-[22px]">
      {windows.map((w) => (
        <ReadoutWindowPanel
          key={w.key}
          campaign={campaign}
          window={w}
          today={today}
          canAct={editable && !agent}
        />
      ))}
      {campaign.verdict ? (
        <VerdictView campaign={campaign} verdict={campaign.verdict} />
      ) : closable ? (
        <VerdictForm
          campaign={campaign}
          windows={windows}
          measurement={measurement.data}
          spend={spend.data === undefined ? undefined : spendTotalOf(spend.data)}
          reads={reads}
        />
      ) : (
        <section aria-label="Final verdict" className={DECISION_BOX}>
          <b className="text-[13px] font-semibold">Final verdict</b>
          <p className="text-[12.5px] text-fg-3">
            {agent
              ? 'Agents cannot record a verdict. Ask a person.'
              : campaign.status === 'measuring'
                ? 'Only the owner or an admin can record the verdict and close this campaign.'
                : 'Available when the campaign ends or is stopped. Closing needs every readout window taken or waived with a reason.'}
          </p>
        </section>
      )}
      <PrePostPanel campaign={campaign} impact={measurement.data?.impact} />
      <HoldoutPanel campaign={campaign} editable={editable} />
    </div>
  );
}
