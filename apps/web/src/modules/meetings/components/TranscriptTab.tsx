import { Button, Icon, Input, Pill, cn } from '@wrapt/ui';
import { useNavigate } from '@tanstack/react-router';
import { Link2, Search } from 'lucide-react';
import {
  useEffect,
  useMemo,
  useRef,
  useState,
  useSyncExternalStore,
  type CSSProperties,
} from 'react';
import { fmtOffset, fmtWhen } from '../format';
import { useFollowAlong } from '../hooks/useFollowAlong';
import type { MeetingWrites } from '../hooks/useMeetingWrites';
import { copyText, type Recording } from '../hooks/useRecording';
import { momentRef, transcriptMsOf } from '../media';
import { holdsTerms, type TranscriptView } from '../hooks/useTranscriptView';
import { useTranscriptWindow } from '../hooks/useTranscriptWindow';
import { listKeep, type ListKeep, type MeetingSearch } from '../search-params';
import type { MeetingDetail, Segment, Speaker } from '../types';
import { PersonDot } from './AvatarStack';
import { Highlight } from './Highlight';

type KeepSearch = ListKeep & Pick<MeetingSearch, 'capture' | 't'>;

const SELECT =
  'h-7 min-w-0 max-w-48 truncate rounded-sm border border-line-control bg-surface px-2 text-sm text-fg outline-none hover:border-fg-3 focus:border-accent focus:[box-shadow:var(--ring-focus)]';

/** The last line that starts at or before `ms`: the line being spoken then. */
function currentSeq(segments: readonly Segment[], ms: number | undefined): number | undefined {
  if (ms === undefined) return undefined;
  let seq: number | undefined;
  for (const s of segments) if (s.start_ms <= ms) seq = s.seq;
  return seq;
}

const NO_SUBSCRIPTION = () => () => undefined;

/**
 * The whole second the recording is at, once it has played or been moved (the mockup marks a line
 * only when `pos > 0`); `undefined` without a player. Re-renders once a second, not per frame.
 */
function usePlaybackSecond(recording: Recording | undefined): number | undefined {
  const controller = recording?.controller;
  const second = useSyncExternalStore(controller?.subscribe ?? NO_SUBSCRIPTION, () => {
    const state = controller?.getState();
    return state && (state.time > 0 || state.playing) ? Math.floor(state.time) : -1;
  });
  return second < 0 ? undefined : second;
}

/** A link to a line of another note: the page, that note and its own time (no shared clock). */
function otherNoteLink(key: string, capture: string | undefined, startMs: number): string {
  const query = new URLSearchParams({ tab: 'transcript' });
  if (capture !== undefined) query.set('capture', capture);
  query.set('t', String(Math.floor(startMs / 1000)));
  return `${window.location.origin}/meetings/${key}?${query.toString()}`;
}

/** An anonymous label the owner may rename: a button that turns into a small field. */
function SpeakerName({
  name,
  speaker,
  editing,
  busy,
  onEdit,
  onCancel,
  onSave,
}: {
  name: string;
  speaker: Speaker | undefined;
  editing: boolean;
  busy: boolean;
  onEdit: (() => void) | undefined;
  onCancel: () => void;
  onSave: (name: string) => void;
}) {
  const [draft, setDraft] = useState(name);
  if (!speaker || !onEdit) return <span className="min-w-0 truncate">{name}</span>;
  if (!editing) {
    return (
      <button
        type="button"
        aria-label={`Rename ${name}`}
        title="Rename this speaker"
        onClick={() => {
          setDraft(name);
          onEdit();
        }}
        className="min-w-0 truncate rounded-xs text-left decoration-dotted underline-offset-2 hover:underline focus-visible:outline-2 focus-visible:outline-accent"
      >
        {name}
      </button>
    );
  }
  return (
    <form
      className="min-w-0 flex-1"
      onSubmit={(e) => {
        e.preventDefault();
        const next = draft.trim();
        if (next === '' || next === name) onCancel();
        else onSave(next);
      }}
    >
      <input
        // eslint-disable-next-line jsx-a11y/no-autofocus
        autoFocus
        aria-label={`Name of ${name}`}
        value={draft}
        disabled={busy}
        maxLength={80}
        onChange={(e) => {
          setDraft(e.target.value);
        }}
        onFocus={(e) => {
          e.target.select();
        }}
        onKeyDown={(e) => {
          if (e.key === 'Escape') {
            e.stopPropagation();
            onCancel();
          }
        }}
        onBlur={() => {
          if (!busy) onCancel();
        }}
        className="h-6 w-full min-w-0 rounded-xs border border-accent bg-surface px-1.5 text-sm font-normal text-fg outline-none"
      />
    </form>
  );
}

function Line({
  segment,
  person,
  terms,
  now,
  rename,
  playable,
  onSeek,
  onCopy,
  window: slot,
}: {
  segment: Segment;
  person: MeetingDetail['people'][number] | undefined;
  terms: readonly string[];
  now: boolean;
  rename: Parameters<typeof SpeakerName>[0] | undefined;
  /** The line plays from its time (the meeting has a recording). */
  playable: boolean;
  onSeek: () => void;
  onCopy: () => void;
  /** Set when only a window of the lines is mounted: where the line sits and how it is measured. */
  window?: {
    index: number;
    count: number;
    style: CSSProperties;
    measure: (element: HTMLLIElement | null) => void;
  };
}) {
  const hit = holdsTerms(segment.text, terms);
  return (
    <li
      {...(slot
        ? {
            ref: slot.measure,
            style: slot.style,
            'data-index': slot.index,
            'aria-posinset': slot.index + 1,
            'aria-setsize': slot.count,
          }
        : {})}
      {...(hit ? { 'data-match': '' } : {})}
      {...(now ? { 'data-now': '', 'aria-current': 'true' as const } : {})}
      className={cn(
        'group/line relative grid grid-cols-[44px_minmax(0,1fr)] gap-3 border-t border-line py-1.75 text-md min-[861px]:grid-cols-[52px_150px_minmax(0,1fr)]',
        // A window has no first child to rely on: the first line is line 0.
        slot ? slot.index === 0 && 'border-t-0' : 'first:border-t-0',
        hit && 'bg-s4/10',
        now && 'shadow-[inset_2px_0_0_var(--accent)]',
      )}
    >
      <button
        type="button"
        title={playable ? 'Play from here' : 'Highlight this line'}
        onClick={onSeek}
        className={cn(
          'self-start pt-0.5 text-left font-mono text-[11.5px] hover:text-accent-ink hover:underline focus-visible:outline-2 focus-visible:outline-accent',
          hit ? 'text-fg-2' : 'text-fg-3',
        )}
      >
        {fmtOffset(segment.start_ms)}
      </button>
      <span className="flex min-w-0 items-start gap-1.75 text-sm font-medium">
        <PersonDot
          person={{
            name: segment.speaker,
            external: person ? !person.internal : true,
            user_id: person?.user_id ?? null,
          }}
        />
        {rename ? (
          <SpeakerName {...rename} />
        ) : (
          <span className="min-w-0 truncate">{segment.speaker}</span>
        )}
      </span>
      <span className="leading-[1.55] max-[860px]:col-start-2">
        <Highlight text={segment.text} terms={terms} />
      </span>
      <button
        type="button"
        aria-label="Copy link to this moment"
        title="Copy link to this moment"
        onClick={onCopy}
        className="absolute top-1.5 right-0 flex size-5.5 items-center justify-center rounded-xs text-fg-3 opacity-0 [@media(hover:none)]:opacity-100 group-hover/line:opacity-100 hover:text-fg focus-visible:opacity-100 focus-visible:outline-2 focus-visible:outline-accent"
      >
        <Icon icon={Link2} size={13} />
      </button>
    </li>
  );
}

/**
 * The Transcript tab (mockup `meetingTranscript`): the matches or "From Granola · N lines", the
 * find field, then a row per line. Without a recording a time highlights its line and sets `?t=`;
 * with one, the line being played is marked, the page follows it, and a time plays from there.
 * D23 adds, quietly beside the find field: the speaker filter and, for a meeting with more
 * than one note, the note the lines come from.
 */
export function TranscriptTab({
  meeting,
  view,
  writes,
  search,
  recording,
}: {
  meeting: MeetingDetail;
  view: TranscriptView;
  writes: MeetingWrites;
  search: KeepSearch;
  recording?: Recording | undefined;
}) {
  const navigate = useNavigate();
  const [renaming, setRenaming] = useState<number>();
  const indexOfSeq = useMemo(
    () => new Map(view.segments.map((segment, index) => [segment.seq, index])),
    [view.segments],
  );
  const notes = [...meeting.captures]
    .filter((c) => c.status === 'imported')
    .sort((a, b) => Number(b.primary) - Number(a.primary));
  // The recording's clock is the primary note's; the API gives another note's lines no anchor of
  // their own, so they are not played, followed or linked by the recording's time.
  const onPlayerClock = view.capture === undefined;
  const player = onPlayerClock ? recording : undefined;
  const second = usePlaybackSecond(player);
  const playedMs =
    second !== undefined && player?.clock ? transcriptMsOf(player.clock, second) : undefined;
  // With a player the clock decides; without one `?t=` marks the line (M0).
  const now = currentSeq(
    view.segments,
    second !== undefined ? playedMs : search.t === undefined ? undefined : search.t * 1000,
  );
  const ready = view.segments.length > 0;
  const mayFollow = useFollowAlong();
  const nowIndex = now === undefined ? undefined : indexOfSeq.get(now);
  const renamingIndex = renaming === undefined ? undefined : indexOfSeq.get(renaming);
  const pinned = useMemo(
    () => (renamingIndex === undefined ? [] : [renamingIndex]),
    [renamingIndex],
  );
  const { listRef, list, located, margin, rows } = useTranscriptWindow({
    count: view.segments.length,
    activeIndex: nowIndex,
    pinned,
    getItemKey: (index) => view.segments[index]?.seq ?? index,
  });
  const { virtual, scrollToIndex } = rows;

  // The lines that hold the terms, by index: find goes to them even when they are not mounted.
  const termsKey = view.terms.join('\n');
  const matchIndexes = useMemo(() => {
    const terms = termsKey === '' ? [] : termsKey.split('\n');
    return view.segments.flatMap((segment, index) =>
      holdsTerms(segment.text, terms) ? [index] : [],
    );
  }, [view.segments, termsKey]);
  // The match last gone to; -1 when none has been.
  const cursor = useRef(-1);
  // New terms wait for their first match; it may arrive with a later page of lines.
  const pendingFirst = useRef(false);
  const goToLine = (index: number): void => {
    if (virtual) scrollToIndex(index, { align: 'center' });
    else list?.children.item(index)?.scrollIntoView({ block: 'center' });
  };
  const goToMatch = (step: 1 | -1): void => {
    const count = matchIndexes.length;
    if (count === 0) return;
    const next =
      cursor.current < 0 ? (step === 1 ? 0 : count - 1) : (cursor.current + step + count) % count;
    cursor.current = next;
    pendingFirst.current = false;
    const index = matchIndexes[next];
    if (index !== undefined) goToLine(index);
  };

  // New terms: wait for the first match.
  useEffect(() => {
    cursor.current = -1;
    pendingFirst.current = termsKey !== '';
  }, [termsKey]);
  // A long transcript goes to the first match as soon as one exists (a browser find cannot see unmounted
  // lines), once per terms: a reader who has moved with Enter is not taken back.
  useEffect(() => {
    const first = matchIndexes[0];
    if (!pendingFirst.current || !located || first === undefined) return;
    pendingFirst.current = false;
    if (!virtual) return;
    cursor.current = 0;
    scrollToIndex(first, { align: 'center' });
    // `scrollToIndex` is not a dependency: only a new first match moves the page.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [matchIndexes, located, virtual]);

  useEffect(() => {
    if (nowIndex === undefined || !ready || !located || !mayFollow()) return;
    // The line is pinned, so it is mounted; a window scrolls by index, which settles as lines measure.
    if (virtual) scrollToIndex(nowIndex, { align: 'center' });
    else list?.querySelector('[data-now]')?.scrollIntoView({ block: 'center' });
    // `mayFollow` reads a ref: asking it is not a dependency.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [now, ready, located]);

  const go = (to: { t?: number; capture?: string | undefined }): void => {
    void navigate({
      to: '/meetings/$key',
      params: { key: meeting.key },
      search: {
        ...listKeep(search),
        tab: 'transcript',
        ...(to.capture === undefined ? {} : { capture: to.capture }),
        ...(to.t === undefined ? {} : { t: to.t }),
      },
      replace: true,
    });
  };

  const speakers = new Map(view.speakers.map((s) => [s.id, s]));
  const people = new Map(meeting.people.map((p) => [p.id, p]));

  if (view.loading) {
    return (
      <p role="status" className="text-md text-fg-3">
        Loading transcript…
      </p>
    );
  }
  if (view.failed) {
    return (
      <div role="alert" className="flex items-center gap-3 text-md text-fg-2">
        <span>The transcript could not be loaded.</span>
        <Button size="sm" onClick={view.retry}>
          Retry
        </Button>
      </div>
    );
  }

  return (
    <section aria-label="Transcript lines" className="flex flex-col gap-2.5">
      <div className="flex flex-wrap items-center gap-2">
        {view.matches > 0 ? (
          <Pill variant="accent">
            {view.matches} match{view.matches > 1 ? 'es' : ''}
          </Pill>
        ) : (
          <span className="text-fg-3">
            From Granola · {view.segments.length} lines
            {player ? ' · select a time to play from there' : ''}
          </span>
        )}
        <span className="flex-1" />
        {notes.length > 1 && (
          <select
            aria-label="Transcript from"
            value={view.capture ?? notes[0]?.id}
            onChange={(e) => {
              const picked = notes.find((c) => c.id === e.target.value);
              go(picked && !picked.primary ? { capture: picked.id } : {});
            }}
            className={SELECT}
          >
            {notes.map((c) => (
              <option key={c.id} value={c.id}>
                {[c.owner?.name ?? 'Note', c.created_at ? fmtWhen(c.created_at) : undefined]
                  .filter(Boolean)
                  .join(' · ')}
              </option>
            ))}
          </select>
        )}
        {view.speakers.length > 1 && (
          <select
            aria-label="Speaker"
            value={view.speaker ?? ''}
            onChange={(e) => {
              view.setSpeaker(e.target.value === '' ? undefined : e.target.value);
            }}
            className={SELECT}
          >
            <option value="">All speakers</option>
            {view.speakers.map((s) => (
              <option key={s.id} value={s.id}>
                {s.display_name}
              </option>
            ))}
          </select>
        )}
        <div className="relative flex w-60 items-center">
          <span className="pointer-events-none absolute left-2.25 flex text-fg-3">
            <Icon icon={Search} size={14} />
          </span>
          <Input
            type="search"
            aria-label="Find in transcript"
            placeholder="Find in transcript"
            value={view.find}
            onChange={(e) => {
              view.setFind(e.target.value);
            }}
            onKeyDown={(e) => {
              if (e.key !== 'Enter') return;
              e.preventDefault();
              goToMatch(e.shiftKey ? -1 : 1);
            }}
            className="w-full pl-7.5"
          />
        </div>
      </div>
      {ready ? (
        <ol
          ref={listRef}
          aria-label="Transcript"
          className={virtual ? 'relative' : 'flex flex-col'}
          {...(virtual ? { style: { height: rows.totalSize } } : {})}
        >
          {(virtual
            ? rows.items.map((item) => ({ index: item.index, start: item.start }))
            : view.segments.map((_, index) => ({ index, start: 0 }))
          ).map(({ index, start }) => {
            const segment = view.segments[index];
            if (!segment) return null;
            const speaker = segment.speaker_id ? speakers.get(segment.speaker_id) : undefined;
            const person = speaker?.participant_id ? people.get(speaker.participant_id) : undefined;
            return (
              <Line
                key={segment.seq}
                segment={segment}
                person={person}
                terms={view.terms}
                now={segment.seq === now}
                {...(virtual
                  ? {
                      window: {
                        index,
                        count: view.segments.length,
                        measure: rows.measureElement,
                        style: {
                          position: 'absolute' as const,
                          top: 0,
                          left: 0,
                          width: '100%',
                          transform: `translateY(${String(start - margin)}px)`,
                        },
                      },
                    }
                  : {})}
                rename={
                  speaker?.renamable && meeting.capabilities.owner
                    ? {
                        name: segment.speaker,
                        speaker,
                        editing: renaming === segment.seq,
                        busy: writes.pending,
                        onEdit: () => {
                          setRenaming(segment.seq);
                        },
                        onCancel: () => {
                          setRenaming(undefined);
                        },
                        onSave: (name) => {
                          void writes.renameSpeaker(speaker.id, name).then((result) => {
                            if (result === 'ok') setRenaming(undefined);
                          });
                        },
                      }
                    : undefined
                }
                playable={player !== undefined}
                onSeek={() => {
                  if (player) player.playFrom(segment.start_ms);
                  else go({ t: Math.floor(segment.start_ms / 1000), capture: view.capture });
                }}
                onCopy={() => {
                  void copyText(
                    onPlayerClock
                      ? momentRef(meeting.key, segment.start_ms)
                      : otherNoteLink(meeting.key, view.capture, segment.start_ms),
                  );
                }}
              />
            );
          })}
        </ol>
      ) : (
        <p className="text-md text-fg-3">No transcript.</p>
      )}
      {view.partial && (
        <p role="alert" className="text-sm text-fg-3">
          The rest of the transcript could not be loaded.{' '}
          <button type="button" className="underline" onClick={view.retry}>
            Try again
          </button>
        </p>
      )}
    </section>
  );
}
