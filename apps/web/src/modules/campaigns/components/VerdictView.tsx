import { Button, Input, Pill, Textarea } from '@wrapt/ui';
import { useMutation } from '@tanstack/react-query';
import { useId, useState } from 'react';
import { notify, useCurrentUser } from '@/shell/sdk';
import { correctVerdict, isProposed } from '../api';
import {
  canCorrectVerdict,
  computedVerdictText,
  followUpDraft,
  overrideText,
  windowLabel,
} from '../measure-model';
import { formatDay, formatMoney } from '../model';
import type { Campaign, Decision, Verdict, WindowKey } from '../types';
import { Field, NewCampaignDialog } from './NewCampaignDialog';
import { isAgentUser, readoutErrorText } from './readout-error';

const DECISION_LABEL: Readonly<Record<Decision, string>> = {
  scale: 'Scale',
  iterate: 'Iterate',
  stop: 'Stop',
};

const KV = 'grid grid-cols-[130px_minmax(0,1fr)] items-center gap-x-3.5 gap-y-2 text-[12.5px]';

/** "launch_30" to "Launch + 30". */
function keyLabel(key: WindowKey): string {
  const [base = 'launch', days = '0'] = key.split('_');
  return windowLabel({ base: base as 'launch' | 'stop', days: Number(days) });
}

/**
 * The recorded verdict (mockup `cpReadout`, `.decision.made`): goal met or missed, the decision,
 * who and when, cost per result, the computed result with an override and its reason, waived
 * readouts, the corrections and the learnings. The owner or an admin can correct the learning, and
 * after scale or iterate the follow-up campaign draft is offered (plan decision 10).
 */
export function VerdictView({ campaign, verdict: v }: { campaign: Campaign; verdict: Verdict }) {
  const id = useId();
  const user = useCurrentUser();
  const mayCorrect = !isAgentUser(user) && canCorrectVerdict(campaign, user);
  const draft = followUpDraft(campaign);
  const [correcting, setCorrecting] = useState(false);
  const [learn, setLearn] = useState(v.learn);
  const [reason, setReason] = useState('');
  const [error, setError] = useState<string>();
  const [followUp, setFollowUp] = useState(false);

  const correct = useMutation({
    mutationFn: () =>
      correctVerdict(
        campaign.key,
        { learn: learn.trim(), reason: reason.trim() },
        campaign.version,
      ),
    onSuccess: (result) => {
      setError(undefined);
      setCorrecting(false);
      setReason('');
      notify({
        title: isProposed(result) ? 'The correction needs review' : 'Verdict corrected',
      });
    },
    onError: (e) => {
      const words = readoutErrorText(e);
      notify({ title: words });
      setError(words);
    },
  });

  return (
    <section
      aria-label="Recorded verdict"
      className="flex flex-col gap-2.5 rounded-md border border-line bg-surface px-4 py-3.5"
    >
      <div className="flex flex-wrap items-center gap-2">
        <b className="text-[13px] font-semibold">{v.met ? 'Goal met' : 'Goal missed'}</b>
        <Pill variant={v.decision === 'scale' ? 'ship' : 'neutral'}>
          {DECISION_LABEL[v.decision]}
        </Pill>
        <span className="text-[12.5px] text-fg-3">
          {v.by.name} · {formatDay(v.at)}
        </span>
      </div>
      <div className={KV}>
        <span className="text-fg-3">Cost per result</span>
        <span>{v.cost_per_result ? formatMoney(v.cost_per_result) : 'Not recorded'}</span>
        <span className="text-fg-3">Computed from the goal</span>
        <span>
          {computedVerdictText(v.computed)}
          {v.override ? `. ${overrideText(v)}` : ''}
        </span>
        {v.waiver ? (
          <>
            <span className="text-fg-3">Readouts waived</span>
            <span>
              {v.waiver.windows.map(keyLabel).join(', ')}: {v.waiver.reason}
            </span>
          </>
        ) : null}
        {v.corrections.map((c) => (
          <div key={`${c.at}-${c.reason}`} className="col-span-2 grid grid-cols-subgrid">
            <span className="text-fg-3">Correction {formatDay(c.at)}</span>
            <span>
              {c.reason} ({c.by.name}). Was: {c.was}
            </span>
          </div>
        ))}
      </div>
      <p className="max-w-[68ch] leading-[1.6]">{v.learn}</p>
      {correcting ? (
        <div className="flex flex-col gap-2.5">
          <Field label="Corrected learnings" id={`${id}-learn`}>
            <Textarea
              id={`${id}-learn`}
              rows={3}
              value={learn}
              onChange={(event) => {
                setLearn(event.target.value);
              }}
            />
          </Field>
          <Field label="Reason for the correction" id={`${id}-reason`}>
            <Input
              id={`${id}-reason`}
              value={reason}
              onChange={(event) => {
                setReason(event.target.value);
              }}
            />
          </Field>
          {error ? (
            <p role="alert" className="text-[12.5px] text-bad-ink">
              {error}
            </p>
          ) : null}
          <div className="flex gap-2">
            <Button
              size="sm"
              variant="primary"
              disabled={reason.trim() === '' || learn.trim() === '' || correct.isPending}
              onClick={() => {
                setError(undefined);
                correct.mutate();
              }}
            >
              Save correction
            </Button>
            <Button
              size="sm"
              variant="ghost"
              onClick={() => {
                setCorrecting(false);
                setLearn(v.learn);
                setReason('');
                setError(undefined);
              }}
            >
              Cancel
            </Button>
          </div>
        </div>
      ) : null}
      {(mayCorrect && !correcting) || draft ? (
        <div className="flex flex-wrap gap-2">
          {mayCorrect && !correcting ? (
            <Button
              size="sm"
              onClick={() => {
                setCorrecting(true);
              }}
            >
              Correct the verdict
            </Button>
          ) : null}
          {draft ? (
            <Button
              size="sm"
              onClick={() => {
                setFollowUp(true);
              }}
            >
              Create a follow-up campaign draft
            </Button>
          ) : null}
        </div>
      ) : null}
      {draft && followUp ? (
        <NewCampaignDialog open initial={draft} onOpenChange={setFollowUp} />
      ) : null}
    </section>
  );
}
