import {
  usePlayerController,
  type MediaController,
  type PlayerChapter,
  type PlayerGap,
  type PlayerPart,
} from '@wrapt/media/player';
import { useEffect, useLayoutEffect, useMemo, useRef, useState, useSyncExternalStore } from 'react';
import {
  LEAD_IN_SECONDS,
  clockOf,
  createSource,
  momentRef,
  playbackSecondsOf,
  playerChaptersOf,
  playerGapsOf,
  playerPartsOf,
  transcriptMsOf,
  type MediaClockView,
} from '../media';
import type { MeetingTab } from '../search-params';
import type { MeetingDetail } from '../types';
import { useMeetingMedia, type MeetingMedia } from './useMeetingMedia';

/** The recording of a meeting as the tabs share it: one player for the life of the page. */
export interface Recording {
  controller: MediaController;
  media: MeetingMedia;
  /** Set once the manifest is there. */
  clock: MediaClockView | undefined;
  parts: PlayerPart[] | undefined;
  gaps: PlayerGap[];
  chapters: PlayerChapter[];
  /** The Recording tab has been opened: the media element is mounted and stays mounted. */
  opened: boolean;
  /** Plays the recording from a moment of the transcript clock (ms) in the Recording tab. */
  playFrom: (transcriptMs: number) => void;
  /** Copies `M-n@mm:ss` for a playback time in seconds. */
  copyLinkAt: (playbackSeconds: number) => Promise<void>;
}

const EMPTY: never[] = [];

/** Copies text; resolves also where the Clipboard API is missing (the link is shown nowhere else). */
export async function copyText(text: string): Promise<void> {
  try {
    await navigator.clipboard.writeText(text);
  } catch {
    // Without permission there is nothing to fall back to; the button simply does not confirm.
  }
}

/**
 * The recording's controller, manifest and clock for one meeting. The manifest is read when the
 * Recording or Transcript tab is open (the Transcript needs the clock to follow the video and to
 * play from a line), or when a chapter or line asks to play. Only a meeting with a stored recording
 * has any of it.
 *
 * `t` is the deep link (`?t=`, seconds on the transcript clock): the player starts 3 s before it.
 */
export function useRecording(
  meeting: MeetingDetail,
  state: {
    tab: MeetingTab;
    t: number | undefined;
    select: (tab: MeetingTab) => void;
    /** The moment (seconds on the transcript clock) after a pause or a seek, for the URL's `t`. */
    moment?: (seconds: number) => void;
  },
): Recording | undefined {
  const has = meeting.has_recording === true && meeting.import.decision !== 'skip';
  const { tab, t, select, moment } = state;
  const [visited, setVisited] = useState(false);
  const [wanted, setWanted] = useState(false);
  const [pending, setPending] = useState<{ ms: number }>();
  const handled = useRef<{ ms: number }>(undefined);
  if (has && tab === 'recording' && !visited) setVisited(true);
  const media = useMeetingMedia(
    meeting.key,
    has && (visited || tab === 'transcript' || tab === 'recording' || wanted),
  );
  const manifest = media.manifest;
  const parts = useMemo(
    () => (manifest && manifest.parts.length > 0 ? playerPartsOf(manifest) : undefined),
    [manifest],
  );
  const clock = useMemo(() => (manifest ? clockOf(manifest) : undefined), [manifest]);
  const gaps = useMemo(() => (manifest ? playerGapsOf(manifest) : EMPTY), [manifest]);
  const chapters = useMemo(() => (manifest ? playerChaptersOf(manifest) : EMPTY), [manifest]);
  const refetch = media.refetch;
  const controller = usePlayerController(has ? parts : undefined, {
    createSource,
    // A refused request: new grants, and the same playback time (ADR-0024).
    refresh: async () => {
      const fresh = await refetch();
      return fresh && fresh.parts.length > 0 ? playerPartsOf(fresh) : undefined;
    },
  });

  // `?t=` follows pause and seek only, never the clock; the URL is updated by the person's own
  // moments, so it must not seek the player again (the deep link below).
  const written = useRef<number>(undefined);
  const quiet = useRef(false);
  useEffect(
    () =>
      controller.onMoment((seconds) => {
        if (quiet.current || !clock || !moment) return;
        const ms = transcriptMsOf(clock, seconds);
        if (ms === undefined) return;
        const at = Math.max(0, Math.floor(ms / 1000));
        written.current = at;
        moment(at);
      }),
    [controller, clock, moment],
  );

  // The deep link: seek before the parts are handed over, so the source starts there.
  const seeked = useRef<string>(undefined);
  useLayoutEffect(() => {
    if (!has || t === undefined || !clock || !parts) return;
    if (written.current === t) return;
    // Not the grant URLs: a refresh swaps them, and the consumed link must not seek again.
    const marker = `${meeting.key}:${String(t)}`;
    if (seeked.current === marker) return;
    seeked.current = marker;
    const at = playbackSecondsOf(clock, t * 1000);
    if (!at) return;
    quiet.current = true;
    controller.seek(at.inside ? Math.max(0, at.seconds - LEAD_IN_SECONDS) : at.seconds);
    quiet.current = false;
  }, [has, t, clock, parts, controller, meeting.key]);

  // A chapter or line asked to play: once the player is ready, seek there and play.
  const ready = useSyncExternalStore(
    controller.subscribe,
    () => controller.getState().status === 'ready' && controller.getState().duration > 0,
  );
  useEffect(() => {
    if (!pending || !clock || !ready || handled.current === pending) return;
    handled.current = pending;
    const at = playbackSecondsOf(clock, pending.ms);
    if (!at) return;
    controller.seek(at.seconds);
    controller.play();
  }, [pending, clock, ready, controller]);

  if (!has) return undefined;
  return {
    controller,
    media,
    clock,
    parts,
    gaps,
    chapters,
    opened: visited,
    playFrom: (ms) => {
      setWanted(true);
      setPending({ ms });
      select('recording');
    },
    copyLinkAt: async (seconds) => {
      const ms = clock ? transcriptMsOf(clock, seconds) : undefined;
      if (ms !== undefined) await copyText(momentRef(meeting.key, ms));
    },
  };
}
