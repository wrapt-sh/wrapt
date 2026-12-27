import { describe, expect, it } from 'vitest';
import {
  absoluteToPlayback,
  layout,
  partLocal,
  playbackToTranscript,
  totalMs,
  transcriptToPlayback,
} from './clock';

/*
 * The vectors of `crates/modules/meetings/impl/src/media/clock.rs`. The backend and
 * the player must map the same moments to the same playback times.
 */
describe('clock_mapping_vectors_match_backend', () => {
  it('a recording that starts five minutes after the transcript', () => {
    const anchor = 1_000_000;
    const parts = layout([['p1', anchor + 300_000, 600_000]]);
    expect(transcriptToPlayback(parts, anchor, 0)).toEqual({ kind: 'next', ms: 0 });
    expect(transcriptToPlayback(parts, anchor, 299_999)).toEqual({ kind: 'next', ms: 0 });
    expect(transcriptToPlayback(parts, anchor, 300_000)).toEqual({ kind: 'at', ms: 0 });
    expect(transcriptToPlayback(parts, anchor, 360_000)).toEqual({ kind: 'at', ms: 60_000 });
    expect(playbackToTranscript(parts, anchor, 60_000)).toBe(360_000);
  });

  it('two parts with a pause between them', () => {
    const anchor = 5_000;
    const parts = layout([
      ['p1', anchor, 600_000],
      ['p2', anchor + 780_000, 420_000],
    ]);
    expect(parts[1]?.offsetMs).toBe(600_000);
    expect(totalMs(parts)).toBe(1_020_000);
    expect(transcriptToPlayback(parts, anchor, 700_000)).toEqual({ kind: 'next', ms: 600_000 });
    expect(transcriptToPlayback(parts, anchor, 599_999)).toEqual({ kind: 'at', ms: 599_999 });
    expect(transcriptToPlayback(parts, anchor, 780_000)).toEqual({ kind: 'at', ms: 600_000 });
    expect(transcriptToPlayback(parts, anchor, 900_000)).toEqual({ kind: 'at', ms: 720_000 });
    expect(playbackToTranscript(parts, anchor, 720_000)).toBe(900_000);
    expect(playbackToTranscript(parts, anchor, 5_000_000)).toBeUndefined();
  });

  it('a time after the recording ends is not in the recording', () => {
    const parts = layout([['p1', 60_000, 120_000]]);
    expect(transcriptToPlayback(parts, 0, 180_000)).toEqual({ kind: 'none' });
    expect(transcriptToPlayback(parts, 0, 10)).toEqual({ kind: 'next', ms: 0 });
  });

  it('cue times are part-local', () => {
    const parts = layout([
      ['p1', 0, 100_000],
      ['p2', 200_000, 100_000],
    ]);
    const second = parts[1];
    expect(second && partLocal(second, 230_000)).toBe(30_000);
  });

  it('a zero-length part holds its own start and absolute time maps through', () => {
    const parts = layout([['p1', 10, 0]]);
    expect(absoluteToPlayback(parts, 10)).toEqual({ kind: 'at', ms: 0 });
  });
});
