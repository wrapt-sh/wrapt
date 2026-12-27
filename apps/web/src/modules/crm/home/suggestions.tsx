import { useQuery } from '@tanstack/react-query';
import { useEffect, useMemo } from 'react';
import {
  listQueryOptions,
  moduleRequest,
  useProjectSlug,
  type Suggestion,
  type SuggestionSourceProps,
} from '@/shell/sdk';
import { keyOf, scopeOf } from '../api';
import type { DealCard } from '../types';

/**
 * Home's "Suggested for you" source of CRM (plan E9, HL4): the person's open deals whose next
 * action is a follow-up due today or overdue. A meeting is never suggested (the next action of kind
 * `meeting` is a call that happens on its own), and neither is a won or lost deal. The date is
 * explicit (`next_action_due<=2026-10-20`), so the list is the person's own day. It reads
 * `collection:deals`, so moving a deal or completing its task refreshes the card. Headless.
 */
const RANK = 1;
const LIMIT = 50;

export const dueFollowUpsQuery = (today: string, project: string | undefined) => {
  const q = `owner:@me status:open next_action_kind:follow_up next_action_due<=${today}`;
  return listQueryOptions<{ items: DealCard[] }>({
    module: 'crm',
    collection: 'deals',
    params: keyOf({ home: 'follow-ups', q }, project),
    fetch: (signal) =>
      moduleRequest<{ items: DealCard[] }>('GET', '/api/v1/deals', {
        query: { q, sort: 'created_at', limit: LIMIT, ...scopeOf(project) },
        signal,
      }),
  });
};

export function dealCards(deals: readonly DealCard[], today: string): Suggestion[] {
  const out: Suggestion[] = [];
  for (const deal of deals) {
    const next = deal.next_action;
    // The list is narrowed by the server; these guard what the filter cannot say per deal.
    if (deal.status !== 'open' || !next || next.kind !== 'follow_up' || !next.due) continue;
    if (next.due > today) continue;
    out.push({
      id: deal.deal,
      module: 'crm',
      ref: deal.deal,
      reason: next.due === today ? 'due today' : 'overdue',
      title: `Prepare the next step for ${deal.company_name}`,
      // Only follow-ups are suggested (the rule above), so the chip can name it.
      short: `Prepare ${deal.company_name}’s follow-up`,
      verb: 'Prepare the follow-up',
      rank: RANK,
      prefill: {
        mode: 'thread',
        text: `Prepare the next step on [[${deal.deal}]]: [[${next.task_key}]].`,
        pills: [{ ref: deal.deal, title: deal.company_name }],
      },
    });
  }
  return out;
}

export default function CrmSuggestions({ report, today }: SuggestionSourceProps) {
  const project = useProjectSlug();
  const { data } = useQuery({ ...dueFollowUpsQuery(today, project), throwOnError: true });
  const cards = useMemo(() => (data ? dealCards(data.items, today) : undefined), [data, today]);
  useEffect(() => {
    if (cards) report(cards);
  }, [cards, report]);
  return null;
}
