import { Check, Info, Lock } from 'lucide-react';
import { useEffect, useState, type ReactNode } from 'react';
import { Panel } from '@/shell/sdk';
import { moneyIn, perMonth } from '../format';
import {
  pricingProblem,
  previewPricing,
  type PricingPreview,
  type PricingProblem,
  type PricingRule,
} from '../pricing-api';

/** How long the draft rests before the preview asks the server (plan D4). */
export const PREVIEW_DELAY_MS = 300;

interface PreviewState {
  preview?: PricingPreview;
  problem?: PricingProblem;
}

/**
 * What saving the draft would change, from `:previewPricing` called 300 ms after the last edit. A
 * `422` (a rule the server refuses) comes back as `problem`, shown in the panel; the figures are the
 * server's, the web adds nothing up. The project currency is an input too: the server prices the
 * draft in it, so a currency change asks again, and an answer given under another currency is never
 * shown (its totals would read in the new one).
 */
export function usePreview(
  rule: PricingRule | undefined,
  slug?: string,
  currency?: string,
): PreviewState {
  const [state, setState] = useState<PreviewState & { currency?: string | undefined }>({});
  const key = rule === undefined ? '' : JSON.stringify(rule);
  useEffect(() => {
    if (key === '') return undefined;
    let live = true;
    const timer = setTimeout(() => {
      const draft = JSON.parse(key) as PricingRule;
      previewPricing(draft, slug).then(
        (preview) => {
          if (live) setState({ preview, currency });
        },
        (error: unknown) => {
          if (live) setState({ problem: pricingProblem(error), currency });
        },
      );
    }, PREVIEW_DELAY_MS);
    return () => {
      live = false;
      clearTimeout(timer);
    };
  }, [key, slug, currency]);
  if (state.currency !== currency) return {};
  return {
    ...(state.preview === undefined ? {} : { preview: state.preview }),
    ...(state.problem === undefined ? {} : { problem: state.problem }),
  };
}

const B = ({ children }: { children: ReactNode }) => <b className="font-semibold">{children}</b>;

function Line({ icon, children }: { icon?: ReactNode; children: ReactNode }) {
  return (
    <div className="flex min-w-0 flex-wrap items-center gap-2 rounded-lg border border-line px-2.5 py-1.75 text-[12.5px]">
      {icon}
      {children}
    </div>
  );
}

/** `old → new (+delta)` of one monthly figure. */
function Change({ from, to, currency }: { from: number; to: number; currency: string }) {
  const delta = to - from;
  const sign = delta >= 0 ? '+' : '−';
  return (
    <span className="font-mono">
      {perMonth(from, currency)} → {perMonth(to, currency)}{' '}
      <span className="font-sans text-fg-3">
        ({sign}
        {perMonth(Math.abs(delta), currency)})
      </span>
    </span>
  );
}

/** "What saving changes": the counts of deals and the old and new totals. */
export function SavePreview({
  state,
  dirty,
  errors,
  currency,
}: {
  state: PreviewState;
  dirty: boolean;
  /** Problems the screen can see itself (a blank unit name). */
  errors: readonly string[];
  currency: string;
}) {
  const { preview, problem } = state;
  const lines = [...errors, ...(problem?.messages ?? [])];
  return (
    <Panel title="What saving changes" note={dirty ? 'Unsaved changes' : 'Nothing to save'}>
      <div className="flex flex-col gap-1.5">
        {preview ? (
          <>
            <Line icon={<Info aria-hidden="true" size={14} />}>
              <span className="min-w-0 flex-1">
                <B>{preview.changed}</B> open{' '}
                {preview.changed === 1 ? 'deal changes' : 'deals change'} value and{' '}
                <B>{preview.kept}</B> overridden or typed{' '}
                {preview.kept === 1 ? 'value keeps its value' : 'values keep their value'}. Won and
                lost deals keep the value they closed with.
                {preview.gone > 0 ? (
                  <>
                    {' '}
                    <B>{preview.gone}</B> open{' '}
                    {preview.gone === 1 ? 'deal uses a price' : 'deals use prices'} you no longer
                    offer: they keep {preview.gone === 1 ? 'it' : 'them'}.
                  </>
                ) : null}
              </span>
            </Line>
            <Line>
              <span className="min-w-0 flex-1">Open pipeline</span>
              <Change
                from={preview.old_total_cents}
                to={preview.new_total_cents}
                currency={currency}
              />
            </Line>
            <Line>
              <span className="min-w-0 flex-1">Weighted</span>
              <Change
                from={preview.old_weighted_cents}
                to={preview.new_weighted_cents}
                currency={currency}
              />
            </Line>
            {preview.old_one_time_cents !== 0 || preview.new_one_time_cents !== 0 ? (
              <Line>
                <span className="min-w-0 flex-1">One-time</span>
                <span className="font-mono">
                  {moneyIn(preview.old_one_time_cents, currency)} →{' '}
                  {moneyIn(preview.new_one_time_cents, currency)}
                </span>
              </Line>
            ) : null}
          </>
        ) : problem ? null : (
          <Line icon={<Check aria-hidden="true" size={14} />}>
            <span className="min-w-0 flex-1 text-fg-3">Working out what saving changes…</span>
          </Line>
        )}
        {lines.length > 0 ? (
          <div role="alert" className="flex flex-col gap-1.5">
            {lines.map((text) => (
              <Line key={text} icon={<Info aria-hidden="true" size={14} />}>
                <span className="min-w-0 flex-1 text-bad-ink">{text}</span>
              </Line>
            ))}
          </div>
        ) : null}
        <Line icon={<Lock aria-hidden="true" size={14} />}>
          <span className="min-w-0 flex-1 text-fg-3">
            Saving is recorded in the audit log. Agents read the result and never change the rule.
          </span>
        </Line>
      </div>
    </Panel>
  );
}
