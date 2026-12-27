import { useEffect } from 'react';
import type { Suggestion, SuggestionSourceProps } from '@/shell/sdk';
import { failureText } from '../format';
import type { ThreadSummary } from '../types';
import { useFailedToday } from './queries';

/** "failed 2 h ago", "failed 25 min ago", "failed just now": coarse, as the card's first line. */
function failedAgo(iso: string, now: number): string {
  const minutes = Math.floor((now - Date.parse(iso)) / 60_000);
  if (!(minutes >= 1)) return 'failed just now';
  if (minutes < 60) return `failed ${String(minutes)} min ago`;
  return `failed ${String(Math.floor(minutes / 60))} h ago`;
}

function suggestionOf(thread: ThreadSummary, now: number): Suggestion {
  const reason = thread.failure ? failureText(thread.failure).replace(/\.$/, '') : '';
  return {
    id: thread.key,
    module: 'threads',
    ref: thread.key,
    reason: failedAgo(thread.finished_at ?? '', now),
    title: `Pick up “${thread.title}” where it stopped`,
    short: `Pick up ${thread.key}`,
    verb: 'Pick it up',
    rank: 2,
    prefill: {
      mode: 'thread',
      text:
        reason === ''
          ? `Continue the work of [[${thread.key}]], which failed.`
          : `Continue the work of [[${thread.key}]], which failed: ${reason}.`,
      pills: [{ ref: thread.key, title: thread.title }],
    },
  };
}

/**
 * Threads' Home suggestion (SHL-FR-143, plan E9; mockup `lpSuggestions`): one card for each of the
 * person's threads that failed today, filling the box with a thread that picks the work up.
 */
export default function ThreadsSuggestions({ report, today, timeZone }: SuggestionSourceProps) {
  const failed = useFailedToday(today, timeZone);
  useEffect(() => {
    // "2 h ago" is worked out when the list changes, not on every render.
    if (failed !== undefined) report(failed.map((thread) => suggestionOf(thread, Date.now())));
  }, [failed, report]);
  return null;
}
