import { pctBp } from '../format';

/**
 * The methodology footnote under every MRR page (mockup, REV-FR-11): where the numbers come from
 * and how they are counted, and the share of MRR that comes from manual overrides.
 */
export function Footnote({ nonStripeBp }: { nonStripeBp: number }) {
  return (
    <p className="max-w-[90ch] text-xs text-fg-3">
      From Stripe through the revenue pipeline. Trials don’t count as MRR until the first paid
      invoice. Discounts reduce MRR. Annual and quarterly plans are normalized to a 30.44-day month.
      Each change is labeled new business, expansion, reactivation, contraction or churn from the
      customer’s MRR before and after it.
      {nonStripeBp > 0
        ? ` ${pctBp(nonStripeBp)} of MRR comes from manual overrides, not Stripe.`
        : ''}
    </p>
  );
}
