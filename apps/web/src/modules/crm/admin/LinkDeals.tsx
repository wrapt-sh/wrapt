import { Button } from '@wrapt/ui';
import { useMutation, useQuery } from '@tanstack/react-query';
import { Check, Info, Lock } from 'lucide-react';
import { useState, type ReactNode } from 'react';
import { notify, Panel } from '@/shell/sdk';
import {
  linkDealsBatched,
  pricingProblem,
  type CatalogPrice,
  type LinkDealsResult,
  type PricingRule,
} from '../pricing-api';
import { isQuantityOne, isSelected, priceName, whyNot } from './offer-model';
import {
  dealsToLinkQuery,
  linkCandidates,
  linkSuggestionsQuery,
  type LinkGroup,
} from './link-deals';

const SKIPPED: Readonly<Record<string, string>> = {
  not_found: 'it no longer exists',
  already_priced: 'it already has a price',
  no_quantity: 'it has no quantity',
  value_differs: 'its value no longer matches this price',
};

function Line({ icon, children }: { icon: ReactNode; children: ReactNode }) {
  return (
    <div className="flex min-w-0 flex-wrap items-center gap-2 rounded-lg border border-line px-2.5 py-1.75 text-[12.5px]">
      {icon}
      {children}
    </div>
  );
}

const B = ({ children }: { children: ReactNode }) => <b className="font-semibold">{children}</b>;

const noun = (n: number, one: string, many: string) => (n === 1 ? one : many);

/**
 * "Link existing deals" (plan D6, `adminCrmBody`'s linkPanel): deals with a value but no Stripe price
 * and the offered price that gives exactly that value. The candidates are the pipeline's deals, closed
 * and typed ones included; the server decides each match with `dry_run`, in batches of at most 500
 * keys, and linking records the price without changing a value. What `:linkDeals` skips (a stale
 * suggestion) is shown with its reason and the list is read again. Company names, never deal keys.
 */
export function LinkDeals({
  saved,
  prices,
  currency,
  pipeline,
}: {
  /** The rule as saved: the server links against it, not against a draft. */
  saved: PricingRule;
  prices: readonly CatalogPrice[];
  currency: string;
  /** The slug of the pipeline being edited. */
  pipeline?: string | undefined;
}) {
  const [skipped, setSkipped] = useState<LinkDealsResult['skipped']>([]);
  const [failure, setFailure] = useState<string>();
  const deals = useQuery(dealsToLinkQuery());
  const offer = saved.offer ?? [];
  const linkable = prices.filter(
    (p) =>
      p.price_type === 'recurring' &&
      whyNot(p, saved, currency) === null &&
      isSelected(offer, p) &&
      !isQuantityOne(offer, p),
  );
  const candidates = linkCandidates(deals.data ?? []);
  const keys = candidates.map((d) => d.deal);
  const names = new Map((deals.data ?? []).map((d) => [d.deal, d.company_name]));
  const suggestions = useQuery({
    ...linkSuggestionsQuery(linkable, keys, pipeline),
    enabled: deals.isSuccess && saved.mode === 'stripe' && linkable.length > 0 && keys.length > 0,
  });
  const groups: LinkGroup[] = suggestions.data ?? [];
  const covered = groups.reduce((n, g) => n + g.deals.length, 0);

  const link = useMutation({
    mutationFn: (group: LinkGroup) =>
      linkDealsBatched(group.price.price_id, group.deals, false, pipeline),
    onSuccess: (result, group) => {
      setFailure(undefined);
      setSkipped(result.skipped);
      notify({ title: `Deals linked to ${priceName(group.price)}; no value changed` });
      void deals.refetch();
    },
    onError: (error) => {
      setFailure(pricingProblem(error).messages.join(' '));
    },
  });

  if (saved.mode !== 'stripe') return null;
  return (
    <Panel title="Link existing deals" note="Until a deal has a price, its typed value stands">
      <div className="flex flex-col gap-1.5">
        {deals.isPending || (suggestions.isFetching && groups.length === 0) ? (
          <Line icon={<Info aria-hidden="true" size={14} />}>
            <span role="status" className="min-w-0 flex-1 text-fg-3">
              Looking for deals to link…
            </span>
          </Line>
        ) : deals.isError || suggestions.isError ? (
          <Line icon={<Info aria-hidden="true" size={14} />}>
            <span role="alert" className="min-w-0 flex-1 text-bad-ink">
              Could not look for deals to link.
            </span>
            <Button
              size="sm"
              onClick={() => {
                void deals.refetch();
                void suggestions.refetch();
              }}
            >
              Try again
            </Button>
          </Line>
        ) : groups.length > 0 ? (
          groups.map((group) => {
            const n = group.deals.length;
            const list = group.deals.map((key) => names.get(key) ?? 'A deal').join(', ');
            return (
              <Line key={group.price.price_id} icon={<Info aria-hidden="true" size={14} />}>
                <span className="min-w-0 flex-1">
                  <B>{n}</B> {noun(n, 'deal gives', 'deals give')} exactly the same value on{' '}
                  <B>{priceName(group.price)}</B>: {list}. Linking changes no value.
                </span>
                <Button
                  size="sm"
                  disabled={link.isPending}
                  onClick={() => {
                    link.mutate(group);
                  }}
                >
                  Link {n} {noun(n, 'deal', 'deals')}
                </Button>
              </Line>
            );
          })
        ) : (
          <Line icon={<Check aria-hidden="true" size={14} />}>
            <span className="min-w-0 flex-1">
              {candidates.length - covered > 0
                ? `${String(candidates.length - covered)} ${noun(candidates.length - covered, 'deal has', 'deals have')} no matching price and stay as they are until someone picks a price on the deal.`
                : 'Every deal with a value is linked to a Stripe price.'}
            </span>
          </Line>
        )}
        {skipped.length > 0 ? (
          <div role="status">
            <Line icon={<Info aria-hidden="true" size={14} />}>
              <span className="min-w-0 flex-1">
                Not linked:{' '}
                {skipped
                  .map(
                    (s) =>
                      `${names.get(s.deal) ?? 'A deal'} (${SKIPPED[s.reason] ?? 'it was skipped'})`,
                  )
                  .join(', ')}
                .
              </span>
            </Line>
          </div>
        ) : null}
        {failure === undefined ? null : (
          <div role="alert">
            <Line icon={<Info aria-hidden="true" size={14} />}>
              <span className="min-w-0 flex-1 text-bad-ink">{failure}</span>
            </Line>
          </div>
        )}
        <Line icon={<Lock aria-hidden="true" size={14} />}>
          <span className="min-w-0 flex-1 text-fg-3">
            Nothing is lost: a deal keeps its value when it is linked, closed deals keep theirs, and
            overridden values stay overridden.
          </span>
        </Line>
      </div>
    </Panel>
  );
}
