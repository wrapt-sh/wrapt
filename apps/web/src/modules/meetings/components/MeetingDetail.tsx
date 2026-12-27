import { Button } from '@wrapt/ui';
import { useNavigate } from '@tanstack/react-router';
import { useId } from 'react';
import { reasonLabel } from '../format';
import { useMeetingWrites, type MeetingWrites } from '../hooks/useMeetingWrites';
import { useTranscriptView } from '../hooks/useTranscriptView';
import { useRecording } from '../hooks/useRecording';
import {
  effectiveTab,
  listKeep,
  tabsOf,
  type ListKeep,
  type MeetingSearch,
  type MeetingTab,
} from '../search-params';
import type { MeetingDetail as Meeting } from '../types';
import { ActionItemsTab } from './ActionItemsTab';
import { MeetingMenu } from './MeetingMenu';
import { MeetingTabs, panelId, tabId } from './MeetingTabs';
import { RecordingTab } from './RecordingTab';
import { SummaryTab } from './SummaryTab';
import { TranscriptTab } from './TranscriptTab';

type DetailSearch = ListKeep & Pick<MeetingSearch, 'tab' | 't' | 'capture'>;

/** The counts after the tab names: the action items still alive, `hot` while one is only suggested. */
function useCounts(meeting: Meeting, matches: number) {
  const alive = meeting.action_items.filter(
    (i) => i.state !== 'dismissed' && i.state !== 'superseded',
  );
  return {
    ...(matches > 0 ? { transcript: { n: matches, hot: true } } : {}),
    ...(alive.length > 0
      ? { actions: { n: alive.length, hot: alive.some((i) => i.state === 'suggested') } }
      : {}),
  };
}

function Notice({ writes }: { writes: MeetingWrites }) {
  if (!writes.notice) return null;
  return (
    <div
      role="alert"
      className="flex items-start gap-3 rounded-md border border-line bg-surface px-3 py-2 text-md"
    >
      <p className="min-w-0 flex-1">
        <b className="font-medium">{writes.notice.title}.</b>{' '}
        <span className="text-fg-2">{writes.notice.text}</span>
      </p>
      <Button size="sm" variant="ghost" onClick={writes.dismiss}>
        Dismiss
      </Button>
    </div>
  );
}

/** A meeting that was not imported: nothing to read, only the reason and the way back. */
function NotImported({ meeting, writes }: { meeting: Meeting; writes: MeetingWrites }) {
  const reason = reasonLabel(meeting.import.reason);
  return (
    <section aria-label="Not imported" className="flex flex-col items-start gap-2">
      <b className="font-medium">Not imported</b>
      {reason && <span className="text-md text-fg-2">{reason}</span>}
      {meeting.capabilities.skip && (
        <Button
          size="sm"
          disabled={writes.pending}
          onClick={() => {
            void writes.unskip();
          }}
        >
          Unskip
        </Button>
      )}
    </section>
  );
}

/**
 * The meeting in the middle column (mockup `meetingDetail`): the title with the small More menu,
 * the underlined tabs and the tab. The tab and the moment are in the URL (`?tab=`, `?t=`); the
 * list's search and chip stay in it too. A meeting with a stored recording has the Recording tab
 * (mockup `MEET_PANES`).
 */
export function MeetingDetail({ meeting, search }: { meeting: Meeting; search: DetailSearch }) {
  const base = useId();
  const navigate = useNavigate();
  const writes = useMeetingWrites(meeting.key);
  const skipped = meeting.import.decision === 'skip';
  const hasRecording = meeting.has_recording === true && !skipped;
  const tab = effectiveTab(search, hasRecording);
  const view = useTranscriptView(meeting, search, tab === 'transcript');
  const counts = useCounts(meeting, view.matches);

  const select = (next: MeetingTab): void => {
    void navigate({
      to: '/meetings/$key',
      params: { key: meeting.key },
      search: {
        ...listKeep(search),
        ...(search.capture ? { capture: search.capture } : {}),
        ...(next === 'summary' ? {} : { tab: next }),
      },
    });
  };

  // The URL follows pause and seek only (ADR-0024): same page, no history entry, no remount.
  const moment = (seconds: number): void => {
    void navigate({
      to: '/meetings/$key',
      params: { key: meeting.key },
      // An explicit tab: without one, `?t=` alone reads as a deep link to the Recording.
      search: (prev) => ({ ...prev, tab, t: seconds }),
      replace: true,
    });
  };
  const recording = useRecording(meeting, { tab, t: search.t, select, moment });

  return (
    <article aria-label="Meeting" className="flex flex-col gap-4.5 px-7 pt-5.5 pb-10">
      <div className="flex items-start gap-3">
        <h2 className="min-w-0 flex-1 text-[21px] leading-tight font-semibold tracking-[-0.015em]">
          {meeting.title}
        </h2>
        <div className="-my-0.5 shrink-0">
          <MeetingMenu meeting={meeting} writes={writes} />
        </div>
      </div>
      <Notice writes={writes} />
      {skipped ? (
        <NotImported meeting={meeting} writes={writes} />
      ) : (
        <>
          <MeetingTabs
            base={base}
            tabs={tabsOf(hasRecording)}
            current={tab}
            counts={counts}
            onSelect={select}
          />
          {tab !== 'recording' && (
            <div
              role="tabpanel"
              id={panelId(base, tab)}
              aria-labelledby={tabId(base, tab)}
              className="flex flex-col gap-4.5"
            >
              {tab === 'summary' && (
                <SummaryTab
                  meeting={meeting}
                  writes={writes}
                  keep={listKeep(search)}
                  recording={recording}
                />
              )}
              {tab === 'transcript' && (
                <TranscriptTab
                  meeting={meeting}
                  view={view}
                  writes={writes}
                  search={search}
                  recording={recording}
                />
              )}
              {tab === 'actions' && (
                <ActionItemsTab meeting={meeting} writes={writes} keep={listKeep(search)} />
              )}
            </div>
          )}
          {recording && (
            // The media element lives here for the whole visit: other tabs hide this panel, they
            // do not unmount it, so position, rate and captions survive a look at the summary.
            <div
              role="tabpanel"
              id={panelId(base, 'recording')}
              aria-labelledby={tabId(base, 'recording')}
              hidden={tab !== 'recording'}
              className="flex flex-col gap-4.5"
            >
              {recording.opened && (
                <RecordingTab
                  meeting={meeting}
                  recording={recording}
                  hidden={tab !== 'recording'}
                />
              )}
            </div>
          )}
        </>
      )}
    </article>
  );
}
