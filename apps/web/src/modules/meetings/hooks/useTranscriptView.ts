import { useState } from 'react';
import { searchTerms } from '../format';
import type { MeetingSearch } from '../search-params';
import type { MeetingDetail } from '../types';
import { useTranscript, type TranscriptLines } from './useTranscript';

/** The lines that hold every term (the mockup's `terms.every(t => text.includes(t))`). */
export const holdsTerms = (text: string, terms: readonly string[]): boolean => {
  const lower = text.toLowerCase();
  return terms.length > 0 && terms.every((t) => lower.includes(t));
};

export interface TranscriptView extends TranscriptLines {
  /** The capture shown: the one in the URL when it is one of the meeting's imported notes. */
  capture: string | undefined;
  speaker: string | undefined;
  setSpeaker: (id: string | undefined) => void;
  find: string;
  setFind: (find: string) => void;
  /** The find box, or the Calls search while it is empty (mockup: `S.trQ || S.meetingQ`). */
  terms: string[];
  /** The lines shown that hold the terms: the Transcript tab's count. */
  matches: number;
}

/**
 * What the Transcript tab and the tab strip share, so the count after "Transcript" is the number
 * of lines the tab shows: the capture, the speaker, the find terms and the lines themselves. The
 * lines are read when the tab is open or a search makes the count matter.
 */
export function useTranscriptView(
  meeting: MeetingDetail,
  search: Pick<MeetingSearch, 'q' | 'capture'>,
  open: boolean,
): TranscriptView {
  const [find, setFind] = useState('');
  const [pick, setPick] = useState<{ capture: string | undefined; id: string }>();
  const capture = meeting.captures.find(
    (c) => c.id === search.capture && c.status === 'imported' && !c.primary,
  )?.id;
  const speaker = pick?.capture === capture ? pick?.id : undefined;
  const terms = searchTerms(find.trim() === '' ? search.q : find);
  const skipped = meeting.import.decision === 'skip';
  const lines = useTranscript(
    meeting.key,
    { capture, speaker },
    !skipped && (open || terms.length > 0),
  );
  return {
    ...lines,
    capture,
    speaker,
    setSpeaker: (id) => {
      setPick(id === undefined ? undefined : { capture, id });
    },
    find,
    setFind,
    terms,
    matches: lines.segments.filter((s) => holdsTerms(s.text, terms)).length,
  };
}
