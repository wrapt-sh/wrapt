import { parseRef } from '@wrapt/api-client/refs';
import { buttonVariants } from '@wrapt/ui';
import { Link } from '@tanstack/react-router';
import { useEntity, type RefComponentProps } from '@/shell/sdk';
import { MeetingChipIcon } from './components/ChipIcon';
import {
  fmtOffset,
  fmtWhen,
  formatDuration,
  importNote,
  insightsNote,
  meetingTime,
  platformLabel,
  plainExcerpt,
} from './format';
import type { MeetingDetail } from './types';

/*
 * The shell slots of a meeting ref (CC2b D22): the chip glyph, the hover card and the peek. One
 * entity query serves all three (`['meetings', 'entity', ref]`), so hovering a chip and then
 * peeking it reads the cache once. The page of the meeting itself is `/meetings/$key`.
 */

export { MeetingChipIcon };

/** The entity once it is complete: a cached list row is only a placeholder. */
function useFull(refId: string): { data: MeetingDetail | undefined; failed: boolean } {
  const query = useEntity(refId);
  return {
    data: query.isPlaceholderData ? undefined : (query.data as MeetingDetail | undefined),
    failed: query.isError,
  };
}

const Loading = () => (
  <p role="status" className="text-sm text-fg-2">
    Loading…
  </p>
);

/** "Oct 20 10:00 · 42 min · Google Meet": when, how long and where. */
function factsLine(meeting: MeetingDetail): string {
  const when = meetingTime(meeting);
  return [
    when === '' ? undefined : fmtWhen(when),
    formatDuration(meeting.duration_seconds),
    platformLabel(meeting.platform),
  ]
    .filter((part): part is string => part !== undefined)
    .join(' · ');
}

/** What the viewer is told instead of content: the lock or skip reason, or the insight state. */
function noteLine(meeting: MeetingDetail): string | undefined {
  const imported = importNote(meeting.import);
  if (imported) return [imported.pill, imported.reason].filter(Boolean).join(': ');
  return insightsNote(meeting.insights_state);
}

const peopleLine = (meeting: MeetingDetail): string => meeting.people.map((p) => p.name).join(', ');

/** The hover card of a meeting ref: title, when, who. */
export function MeetingHoverCard({ refId }: RefComponentProps) {
  const { data, failed } = useFull(refId);
  if (failed) return <p className="text-sm text-fg-2">Could not load this meeting.</p>;
  if (!data) return <Loading />;
  return (
    <div className="flex flex-col gap-1.5">
      <p className="min-w-0 truncate text-md font-medium">{data.title}</p>
      <p className="text-sm text-fg-2">{factsLine(data)}</p>
      {data.people.length > 0 ? <p className="text-sm text-fg-2">{peopleLine(data)}</p> : null}
    </div>
  );
}

/** The peek of a meeting: title, facts, participants, the beginning of Granola's summary. */
export function MeetingPeek({ refId }: RefComponentProps) {
  const { data, failed } = useFull(refId);
  if (failed) return <p className="text-md text-fg-2">Could not load this meeting.</p>;
  if (!data) return <Loading />;
  const note = noteLine(data);
  const excerpt = plainExcerpt(data.summary?.markdown, 240);
  // `M-41@01:40` opens the meeting at that moment (ADR-0026): the Recording tab, or the Transcript.
  const parsed = parseRef(refId);
  const anchor = parsed.ok && parsed.value.type === 'key' ? parsed.value.anchor : undefined;
  const moment = anchor?.type === 'time' ? anchor.seconds : undefined;
  return (
    <div role="group" aria-label="Meeting summary" className="flex flex-col gap-3">
      <h3 className="text-md font-semibold">{data.title}</h3>
      <p className="text-sm text-fg-2">{factsLine(data)}</p>
      {data.people.length > 0 ? (
        <p className="text-sm text-fg-2">
          <span className="text-fg-3">With </span>
          {peopleLine(data)}
        </p>
      ) : null}
      {note ? <p className="text-sm text-fg-3">{note}</p> : null}
      {excerpt ? <p className="text-md">{excerpt}</p> : null}
      <div>
        <Link
          to="/meetings/$key"
          params={{ key: data.key }}
          {...(moment === undefined ? {} : { search: { t: moment } })}
          className={buttonVariants({ size: 'sm' })}
        >
          {moment === undefined ? 'Open meeting' : `Open at ${fmtOffset(moment * 1000)}`}
        </Link>
      </div>
    </div>
  );
}
