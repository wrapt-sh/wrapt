import { useEffect, useMemo } from 'react';
import type { Suggestion, SuggestionSourceProps } from '@/shell/sdk';
import { localDate, useRunningTests } from './queries';

/**
 * A/B Tests' Home suggestion (SHL-FR-143, plan E9; mockup `lpSuggestions`): for each running test
 * of the person whose end date is today or earlier (their local date), a card that asks an agent
 * to summarize it and propose a decision. It fills the Ask box, so it shows once Ask exists (HL6).
 */
export default function AbSuggestions({ report, today, timeZone }: SuggestionSourceProps) {
  const tests = useRunningTests({ mine: true });
  const items = useMemo<Suggestion[] | undefined>(() => {
    if (tests === undefined) return undefined;
    return tests.flatMap((t) => {
      if (!t.end_date) return [];
      const end = localDate(t.end_date, timeZone);
      if (end > today) return [];
      return [
        {
          id: t.key,
          module: 'ab' as const,
          ref: t.key,
          reason: end === today ? 'ends today' : 'past its end date',
          title: `Summarize ${t.key} and propose a decision`,
          short: `Summarize ${t.key}`,
          verb: 'Summarize and decide',
          rank: 0,
          prefill: {
            mode: 'ask',
            text: `Summarize [[${t.key}]] and propose a decision.`,
            pills: [{ ref: t.key, title: t.title }],
          },
        },
      ];
    });
  }, [tests, today, timeZone]);
  useEffect(() => {
    if (items !== undefined) report(items);
  }, [items, report]);
  return null;
}
