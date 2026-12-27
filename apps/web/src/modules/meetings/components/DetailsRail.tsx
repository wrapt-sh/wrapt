import { Icon, Pill } from '@wrapt/ui';
import { useQuery } from '@tanstack/react-query';
import { Video } from 'lucide-react';
import { useId, type ReactNode } from 'react';
import { EntityChip, usePluginEnabled } from '@/shell/sdk';
import {
  formatDuration,
  meetingTime,
  meetingTypeLabel,
  organisationOf,
  platformLabel,
  railDate,
  timeRange,
} from '../format';
import { meetingLinksQuery } from '../requests';
import { companiesOf, type MeetingDetail } from '../types';
import { PersonDot } from './AvatarStack';
import { CustomerList } from './CustomerList';
import { SeriesSettings } from './SeriesSettings';
import { ShareSection } from './ShareSection';
import { TaskLine } from './TaskLine';

function RailSection({
  title,
  count,
  children,
}: {
  title: string;
  count?: number | undefined;
  children: ReactNode;
}) {
  const id = useId();
  return (
    <section aria-labelledby={id}>
      <h3 id={id} className="mb-1.75 text-2xs font-medium tracking-eyebrow text-fg-3 uppercase">
        {title}
        {count !== undefined && (
          <>
            {' '}
            <span className="font-mono">{count}</span>
          </>
        )}
      </h3>
      {children}
    </section>
  );
}

/**
 * The details rail (mockup `meetingSide`): the type, the Customer section (CRM companies, with the
 * Add to CRM prompt), the platform, the date and time, the people with their organisation, the
 * decisions, and the tasks and notes that came from the meeting.
 */
export function DetailsRail({ meeting }: { meeting: MeetingDetail }) {
  const links = useQuery(meetingLinksQuery(meeting.key));
  const when = meetingTime(meeting);
  const date = when === '' ? undefined : railDate(when);
  const decisions = meeting.decisions.filter((d) => d.state === 'active');
  const taskTexts = new Map<string, string>();
  for (const i of meeting.action_items) {
    // A suggestion Tasks still holds is not a task of the meeting yet.
    if (i.task_ref && i.state !== 'suggested' && !taskTexts.has(i.task_ref))
      taskTexts.set(i.task_ref, i.text);
  }
  const taskRefs = [...taskTexts.keys()];
  const notes = (links.data ?? []).filter((l) => l.other.ref.split('-')[0] === 'N');
  const platform = platformLabel(meeting.platform);
  const companies = companiesOf(meeting);
  // The Customer section links to CRM companies and offers "Add to CRM": both need the plugin (PL7).
  const crm = usePluginEnabled('crm');
  const suggestions = crm ? (meeting.crm_suggestions ?? []) : [];
  return (
    <aside
      aria-label="Meeting details"
      className="flex min-h-0 flex-col gap-4.5 overflow-y-auto border-t border-line bg-bg px-4 pt-3.5 pb-6 min-[861px]:border-t-0 min-[861px]:border-l"
    >
      <RailSection title="Meeting type">
        <div className="flex min-w-0 items-center gap-2 text-sm">
          <span>{meetingTypeLabel(meeting)}</span>
          <span className="ml-auto whitespace-nowrap text-fg-3">
            {meeting.kind === 'external' ? 'External' : 'Internal'}
          </span>
        </div>
      </RailSection>

      <ShareSection meeting={meeting} />

      {(companies.length > 0 || suggestions.length > 0) && (
        <RailSection title="Customer">
          <CustomerList meeting={meeting} />
        </RailSection>
      )}

      {meeting.series && (
        <RailSection title="Series">
          <SeriesSettings seriesId={meeting.series.id} title={meeting.series.title} />
        </RailSection>
      )}

      <RailSection title="Platform">
        <Pill>
          <Icon icon={Video} size={12} />
          {platform ?? 'Not known'}
        </Pill>
      </RailSection>

      {date && (
        <RailSection title="Date and time">
          <div className="flex flex-col gap-0.75 text-md">
            <span>
              {date.text}
              {date.today && <span className="text-fg-3"> · today</span>}
            </span>
            <span className="font-mono text-sm">
              {timeRange(when, meeting.duration_seconds)}
              {formatDuration(meeting.duration_seconds) && (
                <span className="text-fg-3"> · {formatDuration(meeting.duration_seconds)}</span>
              )}
            </span>
          </div>
        </RailSection>
      )}

      <RailSection title="Participants" count={meeting.people.length}>
        <ul className="flex flex-col gap-1.75 text-md">
          {meeting.people.map((p) => (
            <li key={p.id} className="flex min-w-0 items-center gap-2">
              <PersonDot person={{ name: p.name, external: !p.internal, user_id: p.user_id }} />
              <span className="min-w-0 truncate">{p.name}</span>
              {!p.internal && organisationOf(p.email, companies) && (
                <span className="ml-auto min-w-0 truncate text-sm text-fg-3">
                  {organisationOf(p.email, companies)}
                </span>
              )}
            </li>
          ))}
        </ul>
      </RailSection>

      <RailSection title="Decisions">
        <ul className="flex flex-col gap-2 text-md leading-[1.45]">
          {decisions.length === 0 ? (
            <li className="text-fg-3">None recorded</li>
          ) : (
            decisions.map((d) => (
              <li
                key={d.id}
                className="flex items-baseline gap-2 before:size-1.5 before:shrink-0 before:-translate-y-0.5 before:rounded-[1px] before:bg-fg-2 before:content-['']"
              >
                <span>{d.text}</span>
              </li>
            ))
          )}
        </ul>
      </RailSection>

      {taskRefs.length > 0 && (
        <RailSection title="Tasks" count={taskRefs.length}>
          <div className="flex flex-col gap-1.5">
            {taskRefs.map((ref) => (
              <TaskLine key={ref} taskRef={ref} fallback={taskTexts.get(ref) ?? ''} />
            ))}
          </div>
        </RailSection>
      )}

      {notes.length > 0 && (
        <RailSection title="Notes" count={notes.length}>
          <div className="flex flex-col gap-1.5">
            {notes.map((n) => (
              <div key={n.link_id} className="flex min-w-0 items-center gap-2 text-sm">
                <EntityChip refId={n.other.ref} title={n.other.title} className="min-w-0" />
              </div>
            ))}
          </div>
        </RailSection>
      )}
    </aside>
  );
}
