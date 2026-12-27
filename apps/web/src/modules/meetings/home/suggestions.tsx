import { useQuery } from '@tanstack/react-query';
import { useEffect, useMemo } from 'react';
import { useProjectSlug, type Suggestion, type SuggestionSourceProps } from '@/shell/sdk';
import { actionItemsQuery } from '../requests';
import type { ActionItemRow } from '../types';

/**
 * Home's "Suggested for you" source of Meetings (plan E9, HL4): the action items of today's
 * meetings that are the person's and not tasks yet become one card per meeting, "Turn the 2 open
 * action items of Weekly planning into tasks". It reads the same list as the Action items tab
 * (`collection:action_items`), so accepting an item refreshes the card. A meeting is never named
 * before it has happened: only meetings with action items have any. Headless: it renders nothing.
 */
const RANK = 3;

export function meetingCards(rows: readonly ActionItemRow[]): Suggestion[] {
  const byMeeting = new Map<string, { title: string; open: number }>();
  for (const row of rows) {
    const found = byMeeting.get(row.meeting);
    if (found) found.open += 1;
    else byMeeting.set(row.meeting, { title: row.meeting_title, open: 1 });
  }
  return [...byMeeting].map(([meeting, { title, open }]) => ({
    id: meeting,
    module: 'meetings',
    ref: meeting,
    reason: '',
    title:
      open === 1
        ? `Turn the open action item of ${title} into a task`
        : `Turn the ${String(open)} open action items of ${title} into tasks`,
    short:
      open === 1
        ? `Turn ${title}’s action item into a task`
        : `Turn ${title}’s ${String(open)} action items into tasks`,
    verb: 'Start a thread',
    rank: RANK,
    prefill: {
      mode: 'thread',
      text: `Turn the action items of [[${meeting}]] into tasks, with owners and due dates.`,
      pills: [{ ref: meeting, title }],
    },
  }));
}

export default function MeetingsSuggestions({ report, today }: SuggestionSourceProps) {
  const project = useProjectSlug();
  const { data } = useQuery({
    ...actionItemsQuery(
      { state: 'suggested', owner: 'me', from: today, to: today },
      undefined,
      project,
    ),
    throwOnError: true,
  });
  const cards = useMemo(() => (data ? meetingCards(data.items) : undefined), [data]);
  useEffect(() => {
    if (cards) report(cards);
  }, [cards, report]);
  return null;
}
