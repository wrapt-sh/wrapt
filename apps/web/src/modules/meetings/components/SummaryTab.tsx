import { Button, Icon, cn } from '@wrapt/ui';
import { parseRef } from '@wrapt/api-client/refs';
import { Markdown } from '@wrapt/ui';
import { useQuery } from '@tanstack/react-query';
import { Link } from '@tanstack/react-router';
import { Check } from 'lucide-react';
import { useState } from 'react';
import { EntityChip, usePluginEnabled } from '@/shell/sdk';
import {
  demoteHeadings,
  dropTitleHeading,
  fmtOffset,
  followUpLabel,
  insightsNote,
  railDate,
} from '../format';
import type { MeetingWrites } from '../hooks/useMeetingWrites';
import { useListSearch } from '../hooks/useListSearch';
import type { Recording } from '../hooks/useRecording';
import { meetingLinksQuery } from '../requests';
import { listKeep, type ListKeep } from '../search-params';
import type { FollowUp, MeetingDetail } from '../types';
import { PersonDot } from './AvatarStack';
import { SummaryEditor } from './SummaryEditor';
import { TaskStatusGlyph } from './TaskStatusGlyph';
import { useTaskFacts } from './TaskLine';

type KeepSearch = ListKeep;

/** The Granola summary (or the edited one) as prose, with Edit for those who may. */
function SummarySection({ meeting, writes }: { meeting: MeetingDetail; writes: MeetingWrites }) {
  const [editing, setEditing] = useState(false);
  // The version the draft is based on: a refresh while editing must not slip a newer one in (a 412
  // is the answer). After a conflict the person has been told, and the next save uses the fresh one.
  const [basedOn, setBasedOn] = useState<number | undefined>();
  const setSearch = useListSearch();
  const summary = meeting.summary;
  const markdown = summary?.markdown ?? '';
  const edited = summary?.source === 'edited';
  return (
    <section aria-labelledby={`${meeting.key}-summary`} className="flex flex-col gap-2.5">
      <div className="flex items-center gap-2">
        <span id={`${meeting.key}-summary`} className="text-fg-3">
          {edited
            ? `Edited${summary.edited_by ? ` by ${summary.edited_by.name}` : ''}`
            : 'From Granola'}
        </span>
        <span className="flex-1" />
        {meeting.capabilities.edit && markdown !== '' && !editing && (
          <Button
            size="sm"
            variant="ghost"
            onClick={() => {
              setBasedOn(meeting.version);
              setEditing(true);
            }}
          >
            Edit
          </Button>
        )}
      </div>
      {editing ? (
        <SummaryEditor
          initial={markdown}
          busy={writes.pending}
          onCancel={() => {
            setEditing(false);
          }}
          onSave={async (next) => {
            const result = await writes.saveSummary(next, basedOn);
            if (result === 'ok') setEditing(false);
            if (result === 'conflict') setBasedOn(undefined);
            return result;
          }}
        />
      ) : markdown === '' ? (
        <p className="text-md text-fg-3">No summary.</p>
      ) : (
        <Markdown
          markdown={demoteHeadings(dropTitleHeading(markdown, meeting.title))}
          className="max-w-[68ch] text-base leading-[1.6]"
          renderRef={(ref, label) =>
            parseRef(ref).ok ? <EntityChip refId={ref} title={label} /> : <>{label ?? ref}</>
          }
        />
      )}
      {meeting.topics.length > 0 && (
        <div className="flex flex-wrap gap-1.25">
          {meeting.topics.map((topic) => (
            <button
              key={topic.slug}
              type="button"
              title={`Find meetings about ${topic.name}`}
              onClick={() => {
                setSearch({ q: topic.name });
              }}
              className="inline-flex h-5 items-center rounded-[5px] bg-sunken px-2 text-sm text-fg-2 shadow-[inset_0_0_0_1px_var(--line)] hover:bg-hover hover:text-fg"
            >
              #{topic.name}
            </button>
          ))}
        </div>
      )}
    </section>
  );
}

/**
 * Chapters (mockup): the time and the title. With a recording a chapter plays from there in the
 * Recording tab; without one it opens the Transcript at that moment.
 */
function ChaptersSection({
  meeting,
  keep,
  recording,
}: {
  meeting: MeetingDetail;
  keep: KeepSearch;
  recording: Recording | undefined;
}) {
  if (meeting.chapters.length === 0) return null;
  return (
    <section aria-labelledby={`${meeting.key}-chapters`} className="mt-5.5 flex flex-col gap-2.5">
      <div className="flex items-center gap-2">
        <h3 id={`${meeting.key}-chapters`} className="text-base font-semibold">
          Chapters
        </h3>
        <span className="text-fg-3">
          {recording ? 'Open the recording at a chapter' : 'Open the transcript at a chapter'}
        </span>
      </div>
      <div className="flex flex-wrap gap-1.5">
        {meeting.chapters.map((chapter) => (
          <Link
            key={chapter.id}
            to="/meetings/$key"
            params={{ key: meeting.key }}
            search={{
              ...listKeep(keep),
              tab: recording ? 'recording' : 'transcript',
              t: Math.floor(chapter.start_ms / 1000),
            }}
            onClick={(event) => {
              // A plain click plays from the chapter; a modified one opens the deep link.
              if (!recording || event.button !== 0 || event.metaKey || event.ctrlKey) return;
              event.preventDefault();
              recording.playFrom(chapter.start_ms);
            }}
            className="inline-flex items-center gap-1.5 rounded-full border border-line px-2 py-0.5 text-sm text-fg-2 hover:border-line-2 hover:text-fg"
          >
            <span className="font-mono text-2xs text-fg-3">{fmtOffset(chapter.start_ms)}</span>
            {chapter.title}
          </Link>
        ))}
      </div>
    </section>
  );
}

/**
 * What the meeting is linked to besides its tasks and notes (those are in the rail): what it was
 * discussed in, and the experiments, threads and the like that link to it. Nothing when empty.
 */
function LinkedSection({ meeting }: { meeting: MeetingDetail }) {
  const links = useQuery(meetingLinksQuery(meeting.key));
  const seen = new Set<string>();
  const items: { ref: string; title: string }[] = [];
  const add = (ref: string, title: string): void => {
    if (!seen.has(ref)) {
      seen.add(ref);
      items.push({ ref, title });
    }
  };
  for (const d of meeting.discussed_in) add(d.ref, d.title);
  for (const link of links.data ?? []) {
    const prefix = link.other.ref.split('-')[0];
    if (prefix !== 'T' && prefix !== 'N') add(link.other.ref, link.other.title);
  }
  if (items.length === 0) return null;
  return (
    <section aria-labelledby={`${meeting.key}-linked`} className="mt-5.5 flex flex-col gap-2.5">
      <h3 id={`${meeting.key}-linked`} className="text-base font-semibold">
        Linked
      </h3>
      <div className="flex flex-wrap gap-1.25">
        {items.map((item) => (
          <EntityChip key={item.ref} refId={item.ref} title={item.title} />
        ))}
      </div>
    </section>
  );
}

/** One open item of the previous occurrence: the box, the text, the owner, the task and where it stands. */
function FollowUpRow({ item }: { item: FollowUp }) {
  const task = item.task_ref ?? undefined;
  const tasksOn = usePluginEnabled('tasks');
  const facts = useTaskFacts(task ?? '', item.text);
  const done = item.ai_status === 'done' || facts.status === 'done';
  const status = followUpLabel(item.ai_status);
  return (
    <li className="flex flex-wrap items-center gap-2.5 border-t border-line px-3 py-2.25 text-md first:border-t-0">
      <span
        aria-hidden="true"
        className={cn(
          'grid size-3.75 flex-none place-items-center rounded-[4px] border-[1.5px]',
          done ? 'border-fg bg-fg text-bg' : 'border-line-2',
        )}
      >
        {done && <Icon icon={Check} size={11} />}
      </span>
      <span className="min-w-50 flex-1">{item.text}</span>
      {item.owner && (
        <span role="img" aria-label={`Owner: ${item.owner.name}`} className="inline-flex">
          <PersonDot
            person={{
              name: item.owner.name,
              external: item.owner.external,
              user_id: item.owner.user_id ?? null,
            }}
          />
        </span>
      )}
      {task && tasksOn && (
        <EntityChip
          refId={task}
          icon={facts.status ? <TaskStatusGlyph status={facts.status} /> : undefined}
          className="min-w-0"
        />
      )}
      {status && <span className="text-sm whitespace-nowrap text-fg-3">{status}</span>}
    </li>
  );
}

/**
 * "Follow-ups from last time" (M2): the previous occurrence's items and what became of them, in the
 * look of the action items (`.actions-list`). Nothing without a previous occurrence.
 */
function FollowUpsSection({ meeting }: { meeting: MeetingDetail }) {
  const items = meeting.follow_ups ?? [];
  if (items.length === 0) return null;
  return (
    <section aria-labelledby={`${meeting.key}-follow-ups`} className="mt-5.5 flex flex-col gap-2.5">
      <h3 id={`${meeting.key}-follow-ups`} className="text-base font-semibold">
        Follow-ups from last time
      </h3>
      <ul className="flex flex-col rounded-md border border-line bg-surface shadow-sm">
        {items.map((item) => (
          <FollowUpRow key={item.action_item_id} item={item} />
        ))}
      </ul>
    </section>
  );
}

/** The follow-up drafts agents proposed and the owner accepted (CC3 D15), as quoted text. */
function DraftsSection({ meeting }: { meeting: MeetingDetail }) {
  const drafts = meeting.drafts ?? [];
  if (drafts.length === 0) return null;
  return (
    <section aria-labelledby={`${meeting.key}-drafts`} className="mt-5.5 flex flex-col gap-2.5">
      <h3 id={`${meeting.key}-drafts`} className="text-base font-semibold">
        Drafts
      </h3>
      {drafts.map((draft) => (
        <article
          key={draft.id}
          aria-label={draft.title}
          className="flex flex-col gap-1.5 rounded-md border border-line bg-surface px-3 py-2.5"
        >
          <div className="flex items-baseline gap-2">
            <b className="font-medium">{draft.title}</b>
            {draft.created_by && <span className="text-sm text-fg-3">{draft.created_by.name}</span>}
          </div>
          <Markdown markdown={draft.body_md} className="text-md leading-[1.55]" />
        </article>
      ))}
    </section>
  );
}

/** "Removed from Granola": the note is gone at the source; what Wrapt kept stays. */
function RemovedFromGranola({ meeting }: { meeting: MeetingDetail }) {
  const at = meeting.source_removed?.at;
  if (!at) return null;
  const day = railDate(at);
  return (
    <p className="text-md text-fg-3">
      Removed from Granola on {day.text}. Wrapt keeps what it imported.
    </p>
  );
}

/**
 * Where the insights stand (D23), quietly, above the Granola summary, which stays: being generated,
 * failed (Retry for those who may), or not generated for private meetings yet.
 */
function InsightsStatus({ meeting, writes }: { meeting: MeetingDetail; writes: MeetingWrites }) {
  switch (meeting.insights_state) {
    case 'queued':
    case 'running':
    case 'awaiting_classification':
      return (
        <p role="status" className="flex items-center gap-2 text-md text-fg-2">
          <span
            aria-hidden="true"
            className="size-1.5 shrink-0 animate-pulse rounded-full bg-good motion-reduce:animate-none"
          />
          Insights are being generated
        </p>
      );
    case 'failed':
      return (
        <div className="flex items-center gap-3 text-md text-fg-2">
          <span>{insightsNote('failed')}</span>
          {meeting.capabilities.regenerate && (
            <Button
              size="sm"
              disabled={writes.pending}
              onClick={() => {
                void writes.retry();
              }}
            >
              Retry
            </Button>
          )}
        </div>
      );
    case 'waiting_eu_route':
      return <p className="text-md text-fg-2">{insightsNote('waiting_eu_route')}</p>;
    default:
      return null;
  }
}

/**
 * The Summary tab (mockup `meetingSummary`): the Granola summary with its topic tags, the chapters
 * and what is linked. The states of the insights come first (G9.6).
 */
export function SummaryTab({
  meeting,
  writes,
  keep,
  recording,
}: {
  meeting: MeetingDetail;
  writes: MeetingWrites;
  keep: KeepSearch;
  recording?: Recording | undefined;
}) {
  return (
    <>
      <InsightsStatus meeting={meeting} writes={writes} />
      <RemovedFromGranola meeting={meeting} />
      <SummarySection meeting={meeting} writes={writes} />
      <FollowUpsSection meeting={meeting} />
      <ChaptersSection meeting={meeting} keep={keep} recording={recording} />
      <DraftsSection meeting={meeting} />
      <LinkedSection meeting={meeting} />
    </>
  );
}
