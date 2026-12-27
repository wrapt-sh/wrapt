import { Icon, Pill } from '@wrapt/ui';
import { Link } from '@tanstack/react-router';
import { Lock } from 'lucide-react';
import {
  fmtOffset,
  fmtWhen,
  formatDuration,
  importNote,
  meetingTime,
  platformLabel,
} from '../format';
import { listKeep, type ListKeep } from '../search-params';
import type { MeetingSummary } from '../types';
import { AvatarStack } from './AvatarStack';
import { Highlight } from './Highlight';

export interface CallRowProps {
  meeting: MeetingSummary;
  selected: boolean;
  terms: readonly string[];
  /** The list's search text, chip and filters, kept in the link so the list stays as it was. */
  keep: ListKeep;
  /** The first moment of the call that matched the search. */
  hit?: { seconds: number; text: string } | undefined;
}

/**
 * One call of the list (mockup `.li`): the title, then when, how long, where and who; a search hit
 * adds the moment and the line. A private call has a lock and one that was not imported a quiet
 * pill with the reason (PRD-03 section 6, D23).
 */
export function CallRow({ meeting, selected, terms, keep: list, hit }: CallRowProps) {
  const note = importNote(meeting.import);
  const when = meetingTime(meeting);
  const facts = [
    when === '' ? undefined : fmtWhen(when),
    formatDuration(meeting.duration_seconds),
    platformLabel(meeting.platform),
  ].filter((part): part is string => part !== undefined);
  const keep = listKeep(list);
  return (
    <Link
      to="/meetings/$key"
      params={{ key: meeting.key }}
      search={hit ? { ...keep, tab: 'transcript', t: hit.seconds } : keep}
      aria-current={selected ? 'page' : undefined}
      data-meeting-key={meeting.key}
      className="group/row flex w-full min-w-0 flex-col gap-1 border-l-2 border-l-transparent px-4 py-2.5 text-left hover:bg-hover aria-[current=page]:bg-selected"
    >
      <span className="flex min-w-0 items-center gap-2">
        {meeting.private && (
          <span
            role="img"
            aria-label="Private meeting"
            title="Private meeting"
            className="inline-flex shrink-0 text-warn-ink"
          >
            <Icon icon={Lock} size={12} />
          </span>
        )}
        <span data-slot="call-title" className="min-w-0 flex-1 truncate font-medium">
          <Highlight text={meeting.title} terms={terms} />
        </span>
        {meeting.import.decision === 'skip' && note && (
          <Pill variant="draft" title={note.reason}>
            {note.pill}
          </Pill>
        )}
      </span>
      <span className="flex flex-wrap items-center gap-2 text-sm text-fg-3 group-aria-[current=page]/row:text-fg-2">
        {facts.map((part) => (
          <span key={part}>{part}</span>
        ))}
        <span className="flex-1" />
        <AvatarStack people={meeting.participants.people} />
      </span>
      {hit && (
        <span className="line-clamp-2 text-sm leading-[1.45] text-fg-2">
          <span className="font-mono text-fg-3 group-aria-[current=page]/row:text-fg-2">
            {fmtOffset(hit.seconds * 1000)}
          </span>{' '}
          <Highlight text={hit.text} terms={terms} />
        </span>
      )}
    </Link>
  );
}
