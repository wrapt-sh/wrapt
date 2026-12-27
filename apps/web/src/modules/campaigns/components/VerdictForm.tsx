import { Button, Input, Textarea } from '@wrapt/ui';
import { useMutation } from '@tanstack/react-query';
import { useId, useState } from 'react';
import { notify } from '@/shell/sdk';
import { closeCampaign, isProposed } from '../api';
import {
  buildVerdict,
  COMPUTED_ON_CLOSE_NOTE,
  costPerResult,
  pendingWindows,
  provisionalText,
  type ResultChoice,
  windowLabel,
} from '../measure-model';
import { formatDay, formatMoney } from '../model';
import type {
  Campaign,
  Decision,
  Measurement,
  Money,
  NewVerdict,
  Proposed,
  ReadoutWindow,
} from '../types';
import { Field } from './NewCampaignDialog';
import { SELECT_CLASS } from './ListControls';
import { readoutErrorText } from './readout-error';

/** The two reads the form needs before it may close: the measurement and the spend. */
export interface FormReads {
  state: 'pending' | 'failed' | 'ready';
  retry: () => void;
}

const DECISIONS: readonly { key: Decision; label: string }[] = [
  { key: 'scale', label: 'Scale' },
  { key: 'iterate', label: 'Iterate' },
  { key: 'stop', label: 'Stop' },
];

/**
 * The final verdict form (mockup `cpReadout`, `.decision`): the computed result (provisional now,
 * decided by the server from the primary window on close, plan decision 8), cost per result
 * (decision 9), an override that needs a reason, the waive reason for windows still pending, the
 * learnings and the decision. Closing goes through `:close`; a refused guard is shown as text.
 */
export function VerdictForm({
  campaign,
  windows,
  measurement,
  spend,
  reads,
  onProposed,
}: {
  campaign: Campaign;
  windows: readonly ReadoutWindow[];
  measurement: Measurement | undefined;
  /** The campaign's spend total (`spendTotalOf`); `undefined` while it loads or without spend. */
  spend: Money | undefined;
  /** Whether the measurement and spend have loaded; closing waits for both (M2). */
  reads: FormReads;
  onProposed?: (proposal: Proposed) => void;
}) {
  const id = useId();
  const [decision, setDecision] = useState<Decision>('iterate');
  const [learn, setLearn] = useState('');
  const [result, setResult] = useState<ResultChoice>('computed');
  const [overrideReason, setOverrideReason] = useState('');
  const [waiveReason, setWaiveReason] = useState('');
  const [errors, setErrors] = useState<string[]>([]);

  const pending = pendingWindows(windows);
  const goal = measurement?.goal ?? null;
  const ready = reads.state === 'ready';
  const nowText = !ready
    ? 'Loading…'
    : goal
      ? provisionalText(goal)
      : 'Now: not measured (provisional)';
  const computable = goal !== null && goal.current !== null;
  const cost = costPerResult(spend, goal?.current ?? null);

  const close = useMutation({
    mutationFn: (verdict: NewVerdict) => closeCampaign(campaign.key, { verdict }, campaign.version),
    onSuccess: (result) => {
      setErrors([]);
      if (isProposed(result)) {
        onProposed?.(result);
        notify({ title: `${campaign.key} close needs review` });
      } else notify({ title: `${campaign.key} closed with a verdict` });
    },
    onError: (e) => {
      const words = readoutErrorText(e);
      notify({ title: words });
      setErrors([words]);
    },
  });

  const submit = (): void => {
    if (!ready) return;
    const built = buildVerdict({
      decision,
      learn,
      result,
      computable,
      overrideReason,
      waiveReason,
      pending: pending.length,
      costPerResult: cost.money,
    });
    if (!built.ok) {
      setErrors(built.errors);
      return;
    }
    setErrors([]);
    close.mutate(built.body);
  };

  return (
    <section
      aria-label="Final verdict"
      className="flex flex-col gap-2.5 rounded-md border border-line bg-surface px-4 py-3.5"
    >
      <b className="text-[13px] font-semibold">Final verdict</b>
      {reads.state === 'pending' ? (
        <p role="status" className="text-[12.5px] text-fg-3">
          Loading the measurement and spend…
        </p>
      ) : null}
      {reads.state === 'failed' ? (
        <div role="alert" className="flex flex-wrap items-center gap-2 text-[12.5px] text-bad-ink">
          Could not load the measurement or spend, so the verdict cannot be closed yet.
          <Button size="sm" onClick={reads.retry}>
            Retry
          </Button>
        </div>
      ) : null}
      <div className="grid gap-3 min-[700px]:grid-cols-2">
        <div className="flex flex-col gap-[5px]">
          <span className="text-sm font-medium text-fg-2">Result, computed from the goal</span>
          <div className="flex flex-col justify-center rounded-sm border border-line-control px-2 py-1.5">
            <span>{nowText}</span>
            <span className="text-[12px] text-fg-3">{COMPUTED_ON_CLOSE_NOTE}</span>
          </div>
        </div>
        <div className="flex flex-col gap-[5px]">
          <span className="text-sm font-medium text-fg-2">Cost per result</span>
          <div className="flex flex-col justify-center rounded-sm border border-line-control px-2 py-1.5">
            <span>{cost.money ? formatMoney(cost.money) : '–'}</span>
            <span className="text-[12px] text-fg-3">
              {cost.money ? 'spend divided by results' : cost.reason}
            </span>
          </div>
        </div>
      </div>
      <div className="grid gap-3 min-[700px]:grid-cols-2">
        <Field
          label={
            computable ? 'Override the computed result (optional)' : 'Set the result (required)'
          }
          id={`${id}-override`}
          {...(ready && !computable
            ? { hint: 'The goal could not be measured: choose Goal met or Goal missed.' }
            : {})}
        >
          <select
            id={`${id}-override`}
            className={SELECT_CLASS}
            value={result}
            onChange={(event) => {
              setResult(event.target.value as ResultChoice);
            }}
          >
            <option value="computed">
              {computable ? 'Keep the computed result' : 'Choose the result'}
            </option>
            <option value="met">Goal met</option>
            <option value="missed">Goal missed</option>
          </select>
        </Field>
        <Field label="Reason for the override" id={`${id}-override-reason`}>
          <Input
            id={`${id}-override-reason`}
            value={overrideReason}
            placeholder="Required if you override"
            onChange={(event) => {
              setOverrideReason(event.target.value);
            }}
          />
        </Field>
      </div>
      {pending.length > 0 ? (
        <Field
          label={`${String(pending.length)} readout ${pending.length === 1 ? 'window' : 'windows'} still pending`}
          id={`${id}-waive`}
          hint={`${pending.map((w) => `${windowLabel(w)} days (${formatDay(w.due_date)})`).join(', ')}. Take them, or waive them to close now.`}
        >
          <Input
            id={`${id}-waive`}
            value={waiveReason}
            placeholder="Waive with reason"
            onChange={(event) => {
              setWaiveReason(event.target.value);
            }}
          />
        </Field>
      ) : null}
      <Field label="Learnings" id={`${id}-learn`}>
        <Textarea
          id={`${id}-learn`}
          rows={3}
          value={learn}
          placeholder="What did we learn that the next campaign should use?"
          onChange={(event) => {
            setLearn(event.target.value);
          }}
        />
      </Field>
      {errors.length > 0 ? (
        <ul role="alert" className="flex flex-col gap-0.5 text-[12.5px] text-bad-ink">
          {errors.map((message) => (
            <li key={message}>{message}</li>
          ))}
        </ul>
      ) : null}
      <div className="flex flex-wrap items-center gap-2">
        <span className="text-fg-3" id={`${id}-decision`}>
          Decision
        </span>
        <div role="group" aria-labelledby={`${id}-decision`} className="flex gap-2">
          {DECISIONS.map((d) => (
            <Button
              key={d.key}
              size="sm"
              variant={decision === d.key ? 'primary' : 'default'}
              aria-pressed={decision === d.key}
              onClick={() => {
                setDecision(d.key);
              }}
            >
              {d.label}
            </Button>
          ))}
        </div>
        <span className="flex-1" />
        <Button variant="primary" disabled={close.isPending || !ready} onClick={submit}>
          Record verdict and close
        </Button>
      </div>
    </section>
  );
}
