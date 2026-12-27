import { Input } from '@wrapt/ui';
import { useMutation } from '@tanstack/react-query';
import { useState } from 'react';
import { signedPct } from '../format';
import type { Experiment, ManualArm, ManualMetric, ResultSnapshot } from '../types';
import { putManualResults } from '../writes';
import { AbDialog } from './AbDialog';
import { Field, SELECT_CLASS, decimal, errorText, wholeNumber } from './form';

type Mode = 'conversions' | 'sums';

interface ArmFields {
  units: string;
  conversions: string;
  sum: string;
  sumSq: string;
}

const EMPTY: ArmFields = { units: '', conversions: '', sum: '', sumSq: '' };

/** One arm's numbers, or the sentence that says what is wrong with them (per arm, ABT-FR-23). */
export function armFrom(
  key: string,
  mode: Mode,
  f: ArmFields,
): { arm: ManualArm } | { error: string } {
  const units = wholeNumber(f.units);
  if (units === undefined || units <= 0) return { error: `Arm ${key}: enter the units.` };
  if (mode === 'conversions') {
    const conversions = wholeNumber(f.conversions);
    if (conversions === undefined) return { error: `Arm ${key}: enter the conversions.` };
    if (conversions > units)
      return { error: `Arm ${key}: conversions cannot be more than the units.` };
    return { arm: { variant_key: key, units, conversions } };
  }
  const sum = decimal(f.sum);
  const sumSq = decimal(f.sumSq);
  if (sum === undefined || sumSq === undefined)
    return { error: `Arm ${key}: enter the sum and the sum of squares.` };
  // The variance cannot be negative: sum of squares >= sum^2 / units.
  if (sumSq * units < sum * sum - 1e-9)
    return { error: `Arm ${key}: the sum of squares is too small for that sum.` };
  return { arm: { variant_key: key, units, sum, sum_sq: sumSq } };
}

/** What the saved snapshot says about the primary metric, in one line. */
function savedLine(snapshot: ResultSnapshot, control: string): string {
  const primary = snapshot.stats.metrics.find((m) => m.role === 'primary');
  const cmp = primary?.comparisons.find((c) => c.status === 'ok');
  if (!cmp || cmp.lift == null || cmp.ci_low == null || cmp.ci_high == null)
    return 'Saved. There is not enough data to compare the arms yet.';
  return `Lift, ${cmp.variant_key} vs ${control}: ${signedPct(cmp.lift)} (95% interval ${signedPct(cmp.ci_low, 0)} to ${signedPct(cmp.ci_high, 0)})`;
}

/**
 * *Enter results* on a stopped or manual-mode test (ABT-FR-23): per metric and arm the units and
 * the conversions, or the sum and the sum of squares for a mean metric. Each arm is checked before
 * anything is sent; the server computes the lift and its 95% interval, which show here after the
 * save, and the snapshot reads "Manual" in the results.
 */
export function ManualResultsDialog({
  experiment: e,
  onClose,
}: {
  experiment: Experiment;
  onClose: () => void;
}) {
  const metrics = [...e.metrics].sort(
    (a, b) => (a.role === 'primary' ? 0 : 1) - (b.role === 'primary' ? 0 : 1),
  );
  const [modes, setModes] = useState<Record<string, Mode>>({});
  const [fields, setFields] = useState<Record<string, ArmFields>>({});
  const [problem, setProblem] = useState<string | undefined>();
  const control = e.variants.find((v) => v.is_control)?.key ?? e.variants[0]?.key ?? 'A';
  const cell = (metric: string, arm: string): ArmFields => fields[`${metric}|${arm}`] ?? EMPTY;
  const setCell = (metric: string, arm: string, field: keyof ArmFields, value: string): void => {
    setFields((all) => ({
      ...all,
      [`${metric}|${arm}`]: { ...(all[`${metric}|${arm}`] ?? EMPTY), [field]: value },
    }));
  };

  const save = useMutation({
    mutationFn: (body: { metrics: ManualMetric[] }) => putManualResults(e.key, body),
    onError: (error) => {
      setProblem(errorText(error));
    },
  });

  const submit = (): void => {
    const out: ManualMetric[] = [];
    for (const m of metrics) {
      const arms: ManualArm[] = [];
      for (const v of e.variants) {
        const r = armFrom(v.key, modes[m.name] ?? 'conversions', cell(m.name, v.key));
        if ('error' in r) {
          setProblem(metrics.length > 1 ? `${m.name}: ${r.error}` : r.error);
          return;
        }
        arms.push(r.arm);
      }
      out.push({ metric: m.name, role: m.role, arms });
    }
    setProblem(undefined);
    save.mutate({ metrics: out });
  };

  return (
    <AbDialog
      title="Enter results"
      description="For a test whose numbers were measured elsewhere. The lift and its 95% interval are computed from what you enter, and the results are marked Manual."
      scope="overlay:ab-manual"
      error={problem}
      submitLabel="Save results"
      pending={save.isPending}
      closeOnly={save.isSuccess}
      onSubmit={submit}
      onClose={onClose}
    >
      {metrics.length === 0 ? (
        <p className="text-fg-3">This test has no metrics yet. Add the primary metric first.</p>
      ) : null}
      {save.isSuccess ? (
        <p role="status" className="rounded-md border border-line bg-sunken px-3 py-2 text-md">
          {savedLine(save.data, control)}
        </p>
      ) : (
        metrics.map((m) => {
          const mode = modes[m.name] ?? 'conversions';
          return (
            <section key={m.name} aria-label={m.name} className="flex flex-col gap-2">
              <div className="flex flex-wrap items-center justify-between gap-2">
                <b className="text-[13px]">{m.name}</b>
                <span className="text-xs text-fg-3">{m.role}</span>
              </div>
              <Field label={`Entry for ${m.name}`}>
                {(id) => (
                  <select
                    id={id}
                    className={SELECT_CLASS}
                    value={mode}
                    onChange={(ev) => {
                      setModes((all) => ({
                        ...all,
                        [m.name]: ev.target.value === 'sums' ? 'sums' : 'conversions',
                      }));
                    }}
                  >
                    <option value="conversions">Units and conversions</option>
                    <option value="sums">Units, sum and sum of squares</option>
                  </select>
                )}
              </Field>
              <div className="flex flex-col gap-2">
                {e.variants.map((v) => {
                  const f = cell(m.name, v.key);
                  const input = (label: string, key: keyof ArmFields) => (
                    <Field label={`${label} in arm ${v.key}`}>
                      {(id) => (
                        <Input
                          id={id}
                          inputMode="decimal"
                          value={f[key]}
                          onChange={(ev) => {
                            setCell(m.name, v.key, key, ev.target.value);
                          }}
                        />
                      )}
                    </Field>
                  );
                  return (
                    <div
                      key={v.key}
                      className="grid grid-cols-[minmax(0,1fr)_repeat(2,minmax(0,2fr))] items-end gap-3 max-[640px]:grid-cols-1"
                    >
                      <span className="pb-2 text-[12.5px] text-fg-2">{`${v.key} · ${v.name}`}</span>
                      {input('Units', 'units')}
                      {mode === 'conversions' ? (
                        input('Conversions', 'conversions')
                      ) : (
                        <div className="grid grid-cols-2 gap-3">
                          {input('Sum', 'sum')}
                          {input('Sum of squares', 'sumSq')}
                        </div>
                      )}
                    </div>
                  );
                })}
              </div>
            </section>
          );
        })
      )}
    </AbDialog>
  );
}
