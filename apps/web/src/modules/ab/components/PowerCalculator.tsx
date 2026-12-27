import { Button, Input } from '@wrapt/ui';
import { useMutation } from '@tanstack/react-query';
import { useState } from 'react';
import { fmtN } from '../format';
import type { PlanResult } from '../types';
import { planSample } from '../writes';
import { ErrorLine, Field, SELECT_CLASS, decimal, errorText } from './form';

/** The sentence under the calculator: the sample, the duration and the server's warning. */
export function planSummary(r: PlanResult): string {
  const perArm = r.units_per_arm[0] ?? 0;
  const arms = r.units_per_arm.length;
  const total = `${fmtN(perArm)} units per arm, ${fmtN(r.total_units)} over ${String(arms)} arms`;
  return r.weeks == null ? total : `${total} · about ${String(r.weeks)} weeks`;
}

/** A catalog metric (C3) pinned at a version: the server reads its baseline and traffic. */
export interface PlanMetric {
  key: string;
  version: number;
}

type PlanKind = 'conversion' | 'mean';

/**
 * The power calculator (ABT-FR-08): the smallest lift worth detecting, with the metric's baseline
 * and the traffic, give the units per arm and the duration (`POST /ab:plan`). With a catalog
 * `metric` (and a saved `audience`) the server fills the baseline, the variance and the eligible
 * traffic from the catalog, so only the lift is asked. Without one (free text, or no metric yet)
 * the person enters them: a control rate in percent for a conversion, or the control mean and its
 * per-unit variance for a mean. With an `experiment` the server writes the plan to that draft;
 * without one it only calculates, and the caller keeps the answer for the draft it is about to
 * create.
 */
export function PowerCalculator({
  experiment,
  arms,
  weights,
  buttonLabel,
  metric,
  audience,
  onResult,
}: {
  experiment?: string | undefined;
  arms: number;
  weights?: readonly number[] | undefined;
  buttonLabel: string;
  metric?: PlanMetric | undefined;
  audience?: string | undefined;
  onResult?: ((result: PlanResult, mde: number) => void) | undefined;
}) {
  const [kind, setKind] = useState<PlanKind>('conversion');
  const [baseline, setBaseline] = useState('');
  const [variance, setVariance] = useState('');
  const [lift, setLift] = useState('');
  const [perDay, setPerDay] = useState('');
  const [invalid, setInvalid] = useState<string | undefined>();
  const run = useMutation({
    mutationFn: (v: {
      baseline: number | undefined;
      variance: number | undefined;
      mde: number;
      perDay: number | undefined;
    }) =>
      planSample({
        ...(metric
          ? { metric: { key: metric.key, version: metric.version } }
          : { metric_type: kind }),
        ...(metric && audience ? { audience } : {}),
        ...(v.baseline === undefined ? {} : { baseline: v.baseline }),
        ...(v.variance === undefined ? {} : { variance: v.variance }),
        mde_rel: v.mde,
        arms,
        ...(weights ? { weights: [...weights] } : {}),
        ...(v.perDay === undefined ? {} : { eligible_units_per_day: v.perDay }),
        ...(experiment ? { experiment } : {}),
      }),
    onSuccess: (result, v) => {
      onResult?.(result, v.mde);
    },
  });

  const calculate = (): void => {
    const b = decimal(baseline);
    const sigma = decimal(variance);
    const m = decimal(lift);
    const d = decimal(perDay);
    if (!metric) {
      if (kind === 'conversion' && (b === undefined || b <= 0 || b >= 100)) {
        setInvalid('The baseline is the control conversion rate, above 0 and below 100%.');
        return;
      }
      if (kind === 'mean' && (b === undefined || b === 0)) {
        setInvalid('The baseline is the control mean per unit, and not 0.');
        return;
      }
      if (kind === 'mean' && (sigma === undefined || sigma <= 0)) {
        setInvalid('The variance per unit is a number above 0.');
        return;
      }
    }
    if (m === undefined || m <= 0) {
      setInvalid('The smallest lift to detect is above 0%.');
      return;
    }
    if (perDay.trim() !== '' && (d === undefined || d <= 0)) {
      setInvalid('Eligible units per day is a number above 0.');
      return;
    }
    setInvalid(undefined);
    run.mutate({
      baseline: metric ? undefined : kind === 'conversion' ? (b ?? 0) / 100 : b,
      variance: metric || kind !== 'mean' ? undefined : sigma,
      mde: m / 100,
      perDay: d,
    });
  };

  return (
    <div role="group" aria-label="Power calculator" className="flex flex-col gap-2.5">
      {metric ? (
        <p className="text-[12.5px] text-fg-3">
          The baseline and the traffic come from the catalog metric (last 28 days)
          {audience ? `, for the audience ${audience}` : ''}.
        </p>
      ) : (
        <Field label="Metric type">
          {(id) => (
            <select
              id={id}
              className={SELECT_CLASS}
              value={kind}
              onChange={(ev) => {
                setKind(ev.target.value === 'mean' ? 'mean' : 'conversion');
              }}
            >
              <option value="conversion">Conversion rate</option>
              <option value="mean">Mean per unit</option>
            </select>
          )}
        </Field>
      )}
      <div className="grid grid-cols-3 gap-3 max-[640px]:grid-cols-1">
        {metric ? null : (
          <Field label={kind === 'conversion' ? 'Baseline rate (%)' : 'Baseline mean'}>
            {(id) => (
              <Input
                id={id}
                inputMode="decimal"
                value={baseline}
                placeholder={kind === 'conversion' ? '4.5' : '12.4'}
                onChange={(ev) => {
                  setBaseline(ev.target.value);
                }}
              />
            )}
          </Field>
        )}
        {metric || kind !== 'mean' ? null : (
          <Field label="Variance per unit">
            {(id) => (
              <Input
                id={id}
                inputMode="decimal"
                value={variance}
                placeholder="85"
                onChange={(ev) => {
                  setVariance(ev.target.value);
                }}
              />
            )}
          </Field>
        )}
        <Field label="Smallest lift to detect (%)">
          {(id) => (
            <Input
              id={id}
              inputMode="decimal"
              value={lift}
              placeholder="10"
              onChange={(ev) => {
                setLift(ev.target.value);
              }}
            />
          )}
        </Field>
        <Field label="Eligible units per day" hint="Optional: gives the duration.">
          {(id) => (
            <Input
              id={id}
              inputMode="decimal"
              value={perDay}
              placeholder="400"
              onChange={(ev) => {
                setPerDay(ev.target.value);
              }}
            />
          )}
        </Field>
      </div>
      <div className="flex flex-wrap items-center gap-2">
        <Button type="button" onClick={calculate} disabled={run.isPending}>
          {buttonLabel}
        </Button>
      </div>
      <ErrorLine message={invalid ?? (run.isError ? errorText(run.error) : undefined)} />
      {run.data ? (
        <div role="status" className="flex flex-col gap-1 text-md">
          <span>{planSummary(run.data)}</span>
          {run.data.applied_to ? (
            <span className="text-fg-3">Saved to the plan of this test.</span>
          ) : null}
          {run.data.warning ? <span className="text-warn-ink">{run.data.warning}</span> : null}
        </div>
      ) : null}
    </div>
  );
}
