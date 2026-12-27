import { Switch } from '@wrapt/ui';
import { useQuery } from '@tanstack/react-query';
import { fmtWhen, importDecision, platformLabel } from '../format';
import { useProjectSlug } from '@/shell/sdk';
import { useMeetingWrites } from '../hooks/useMeetingWrites';
import { meetingQuery, upcomingMeetingsQuery } from '../requests';
import type { MeetingSummary } from '../types';
import { Panel } from './Panel';

/** A skip a person made can be taken back; one the rules made cannot. */
const BY_PERSON = new Set(['manual_skip', 'objection']);

function Row({ meeting }: { meeting: MeetingSummary }) {
  // The summary has no capabilities; the meeting does, and its version for `If-Match`.
  const detail = useQuery(meetingQuery(meeting.key));
  const writes = useMeetingWrites(meeting.key);
  const info = meeting.import;
  const skipped = info.decision === 'skip';
  const decision = importDecision(info);
  const caps = detail.data?.capabilities;
  const byPerson = info.reason !== null && info.reason !== undefined && BY_PERSON.has(info.reason);
  const locked = skipped && !byPerson;
  const disabled = caps === undefined || !caps.skip || locked || writes.pending;
  const why = locked
    ? `${decision.reason ?? 'A rule decided this'}: a skip made by a rule cannot be undone here.`
    : caps && !caps.skip
      ? 'Only the meeting owner or an invited colleague can skip a meeting.'
      : undefined;
  const label = `Don't import ${meeting.title}`;
  const when = meeting.scheduled_start ?? '';
  return (
    <li className="flex min-w-0 flex-wrap items-center gap-x-2.5 gap-y-1 border-t border-line py-2 first:border-t-0">
      <span className="w-32.5 flex-none font-mono text-xs text-fg-3">
        {when === '' ? '' : fmtWhen(when)}
      </span>
      <span className="min-w-0 flex-1 truncate">{meeting.title}</span>
      <span className="text-fg-3">{platformLabel(meeting.platform)}</span>
      <span className="text-xs text-fg-3">
        {decision.label}
        {decision.reason && ` · ${decision.reason}`}
      </span>
      <Switch
        className="h-3.75 w-6.5 [&_[data-slot=switch-thumb]]:size-2.75 data-checked:[&_[data-slot=switch-thumb]]:translate-x-2.75"
        aria-label={label}
        checked={skipped}
        disabled={disabled}
        {...(why ? { title: why } : {})}
        onCheckedChange={(next) => {
          void (next ? writes.skip('manual_skip') : writes.unskip());
        }}
      />
      {writes.notice && (
        <span role="alert" className="basis-full text-xs text-bad-ink">
          {writes.notice.text}
        </span>
      )}
    </li>
  );
}

/**
 * The mockup's "Next recordings", in M0 "Next meetings": the calendar meetings still to come with
 * what the rules decided and a "Don't import" switch for the people who may skip them. The rows are
 * not links: the Calls list does not show meetings that have not happened.
 */
export function NextMeetingsPanel() {
  const project = useProjectSlug();
  const upcoming = useQuery(upcomingMeetingsQuery(project));
  const rows = [...(upcoming.data?.items ?? [])].sort((a, b) =>
    (a.scheduled_start ?? '').localeCompare(b.scheduled_start ?? ''),
  );
  return (
    <Panel title="Next meetings">
      {upcoming.isError ? (
        <p role="alert" className="py-1.5 text-md text-fg-3">
          Could not load the next meetings.
        </p>
      ) : upcoming.data === undefined ? (
        <div
          role="status"
          aria-label="Loading next meetings"
          className="h-12 animate-pulse rounded-md bg-sunken motion-reduce:animate-none"
        />
      ) : rows.length === 0 ? (
        <p className="py-1.5 text-md text-fg-3">No upcoming meetings with a video link.</p>
      ) : (
        <ul className="flex flex-col">
          {rows.map((m) => (
            <Row key={m.key} meeting={m} />
          ))}
        </ul>
      )}
    </Panel>
  );
}
