import { describe, expect, it } from 'vitest';
import {
  intervalAt,
  mmss,
  parseThumbs,
  parseTimeline,
  spoken,
  splitVoice,
  swingBetween,
  thumbAt,
} from './media-data';

describe('media data', () => {
  it('reads the voice span of a caption cue', () => {
    expect(splitVoice('<v Maya Chen>Thanks for joining.')).toEqual({
      speaker: 'Maya Chen',
      text: 'Thanks for joining.',
    });
    expect(splitVoice('No voice here')).toEqual({ speaker: undefined, text: 'No voice here' });
    expect(splitVoice('<v Sofia Reyes>Two\nlines</v>').text).toBe('Two lines');
  });

  it('resolves thumbnail tiles against the VTT and finds the cue at a time', () => {
    const cues = parseThumbs(
      'WEBVTT\n\n00:00:00.000 --> 00:00:10.000\nthumbs/sprite_001.jpg#xywh=0,0,160,90\n\n00:00:10.000 --> 00:00:12.000\nthumbs/sprite_001.jpg#xywh=160,0,160,90\n',
      'https://media.example/m/thumbs.vtt',
    );
    expect(cues).toHaveLength(2);
    expect(cues[1]).toMatchObject({ url: 'https://media.example/m/thumbs/sprite_001.jpg', x: 160 });
    expect(thumbAt(cues, 4000)?.x).toBe(0);
    expect(thumbAt(cues, 11_000)?.x).toBe(160);
  });

  it('takes the largest swing of the peaks between two fractions', () => {
    const peaks = { bits: 16, data: [-100, 100, -16384, 16384, -50, 50, 0, 0] };
    expect(swingBetween(peaks, 0, 0.25)).toBeCloseTo(100 / 32768);
    expect(swingBetween(peaks, 0, 1)).toBeCloseTo(0.5);
    expect(swingBetween({ bits: 16, data: [] }, 0, 1)).toBe(0);
  });

  it('finds intervals and formats times', () => {
    const t = parseTimeline({
      speaking: [{ speaker: 'A', start_ms: 0, end_ms: 1000 }, { nope: true }],
    });
    expect(t.speaking).toHaveLength(1);
    expect(intervalAt(t.speaking, 999)?.speaker).toBe('A');
    expect(intervalAt(t.speaking, 1000)).toBeUndefined();
    expect(mmss(754)).toBe('12:34');
    expect(mmss(4000)).toBe('66:40');
    expect(spoken(754)).toBe('12 minutes 34 seconds');
    expect(spoken(1)).toBe('1 second');
  });
});
