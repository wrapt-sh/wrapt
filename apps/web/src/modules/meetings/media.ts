import {
  createSourceAdapter,
  layout,
  playbackToTranscript,
  transcriptToPlayback,
  type PartClock,
  type PlayerChapter,
  type PlayerGap,
  type PlayerPart,
  type SourceAdapter,
} from '@wrapt/media/player';
import { fmtOffset } from './format';
import type { MediaManifest } from './types';

/*
 * What the Recording tab, the Transcript tab and the Summary chapters share about playback: the
 * manifest as the player's props, and the clock mapping. Links, transcript lines and
 * chapters use the transcript clock; the player uses the playback clock; `@wrapt/media/player`
 * holds the one mapping, tested against the backend's vectors.
 */

/** The player's source adapter; a seam for tests (jsdom plays nothing). */
export const createSource = (): SourceAdapter => createSourceAdapter();

const ms = (iso: string): number => Date.parse(iso);

export interface MediaClockView {
  parts: PartClock[];
  /** The absolute time of the first transcript line, ms since the epoch. */
  anchorMs: number;
}

/** The manifest's three clocks as the player's parts and anchor. */
export function clockOf(manifest: MediaManifest): MediaClockView {
  const parts = layout(
    manifest.clock.parts.map((p) => [p.recording_id, ms(p.started_at), p.duration_ms] as const),
  );
  const anchor = manifest.clock.transcript_started_at;
  return { parts, anchorMs: anchor ? ms(anchor) : (parts[0]?.startedMs ?? 0) };
}

export function playerPartsOf(manifest: MediaManifest): PlayerPart[] {
  return manifest.parts.map((p) => ({
    id: p.recording_id,
    offsetMs: p.offset_ms,
    durationMs: p.duration_ms,
    hls: p.hls,
    hasVideo: p.has_video,
    captionsUrl: p.captions[0]?.url,
    peaksUrl: p.waveform ?? undefined,
    thumbsUrl: p.thumbnails ?? undefined,
  }));
}

/** "Recording paused 11:20 to 11:23" at the boundary where the next part starts. */
export function playerGapsOf(manifest: MediaManifest): PlayerGap[] {
  const clock = (iso: string): string =>
    new Date(iso).toLocaleTimeString('en-GB', { hour: '2-digit', minute: '2-digit' });
  return manifest.gaps.flatMap((gap) => {
    const next = manifest.parts.find((p) => ms(p.started_at) >= ms(gap.to));
    return next
      ? [
          {
            atMs: next.offset_ms,
            label: `Recording paused ${clock(gap.from)} to ${clock(gap.to)}`,
          },
        ]
      : [];
  });
}

/** The chapters that are inside the recording, on the playback clock. */
export function playerChaptersOf(manifest: MediaManifest): PlayerChapter[] {
  return manifest.chapters.flatMap((c) =>
    typeof c.playback_ms === 'number' ? [{ playbackMs: c.playback_ms, title: c.title }] : [],
  );
}

/** Where a moment of the transcript clock plays, in seconds on the playback clock. */
export function playbackSecondsOf(
  clock: MediaClockView,
  transcriptMs: number,
): { seconds: number; inside: boolean } | undefined {
  const at = transcriptToPlayback(clock.parts, clock.anchorMs, transcriptMs);
  return at.kind === 'none' ? undefined : { seconds: at.ms / 1000, inside: at.kind === 'at' };
}

/** The transcript time of a playback time in seconds (ms), if the moment is in the recording. */
export function transcriptMsOf(clock: MediaClockView, playbackSeconds: number): number | undefined {
  return playbackToTranscript(clock.parts, clock.anchorMs, Math.round(playbackSeconds * 1000));
}

/** "Copy link at current time": `M-41@01:40`, the transcript clock (ADR-0026). */
export const momentRef = (key: string, transcriptMs: number): string =>
  `${key}@${fmtOffset(Math.max(0, Math.floor(transcriptMs / 1000) * 1000))}`;

/** A deep link seeks three seconds before the moment (ADR-0024). */
export const LEAD_IN_SECONDS = 3;
