import { useQuery } from '@tanstack/react-query';
import { parseRef } from '@wrapt/api-client/refs';
import { companyQuery, dealQuery, pendingProposalsQuery, pipelineQuery } from '../api';
import type { Company, Deal, DealSummary, Pipeline } from '../types';

/** `D-n`: a deal key, which opens its company with that deal selected. */
export function isDealRef(refId: string): boolean {
  const parsed = parseRef(refId);
  return parsed.ok && parsed.value.type === 'key' && parsed.value.prefix === 'D';
}

/**
 * What the company drawer and the company page show for `?peek=C-n` or `?peek=D-n`.
 *
 * The selected deal is the one named by a `D-n` ref; for `C-n` it is the open deal, else the
 * latest closed one. The company carries every live deal (`deals`, open first); the full deal
 * (version, next action, close facts) is read apart.
 */
export function useCompanyDrawer(refId: string): {
  company: Company | undefined;
  summary: DealSummary | undefined;
  deal: Deal | undefined;
  pipeline: Pipeline | undefined;
  /** How many pending review proposals target the company. */
  toReview: number;
  /** The merged key that was asked for (`redirected_from`), and the key to show instead. */
  redirect: { from: string; to: string } | undefined;
  isError: boolean;
  isPending: boolean;
} {
  const byDeal = isDealRef(refId);
  const named = useQuery({ ...dealQuery(refId), enabled: byDeal });
  const companyKey = byDeal ? named.data?.company.key : refId;
  const company = useQuery({
    ...companyQuery(companyKey ?? ''),
    enabled: companyKey !== undefined,
  });
  const deals = company.data?.deals ?? [];
  const summary =
    (byDeal ? deals.find((d) => d.key === refId) : undefined) ??
    deals.find((d) => d.status === 'open') ??
    deals[0];
  const deal = useQuery({
    ...dealQuery(summary?.key ?? ''),
    enabled: summary !== undefined,
  });
  const pipeline = useQuery(pipelineQuery());
  const proposals = useQuery({
    ...pendingProposalsQuery(companyKey ?? ''),
    enabled: companyKey !== undefined,
  });
  const from = byDeal ? named.data?.redirected_from : company.data?.redirected_from;
  const to = byDeal ? named.data?.key : company.data?.key;
  return {
    redirect: from && to ? { from, to } : undefined,
    company: company.data,
    summary,
    deal: deal.data,
    pipeline: pipeline.data,
    toReview: proposals.data?.items.length ?? 0,
    isError: company.isError || named.isError,
    isPending: company.isPending || (byDeal && named.isPending),
  };
}
