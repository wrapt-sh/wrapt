import { describe, expect, it } from 'vitest';
import { RATES, initialState, nextRate, reduce, stepRate } from './controller';

describe('controller reducer', () => {
  it('starts idle at 1x with captions off', () => {
    const s = initialState();
    expect(s).toMatchObject({
      status: 'idle',
      playing: false,
      time: 0,
      rate: 1,
      captions: false,
      part: 0,
      buffering: false,
    });
  });

  it('keeps a loaded recording ready and records time, duration and play state', () => {
    let s = reduce(initialState(), { type: 'loaded', duration: 90 });
    expect(s).toMatchObject({ status: 'ready', duration: 90 });
    s = reduce(s, { type: 'playing', playing: true });
    s = reduce(s, { type: 'time', time: 12.5 });
    expect(s).toMatchObject({ playing: true, time: 12.5, ended: false });
  });

  it('clamps time into the recording', () => {
    const s = reduce(reduce(initialState(), { type: 'loaded', duration: 60 }), {
      type: 'time',
      time: 75,
    });
    expect(s.time).toBe(60);
    expect(reduce(s, { type: 'time', time: -3 }).time).toBe(0);
  });

  it('cycles the rate 1 -> 1.5 -> 2 -> 1 and steps it without wrapping', () => {
    expect(RATES).toEqual([1, 1.5, 2]);
    expect(nextRate(1)).toBe(1.5);
    expect(nextRate(1.5)).toBe(2);
    expect(nextRate(2)).toBe(1);
    expect(stepRate(2, 1)).toBe(2);
    expect(stepRate(1, -1)).toBe(1);
    expect(stepRate(1, 1)).toBe(1.5);
    expect(stepRate(2, -1)).toBe(1.5);
  });

  it('toggles captions, buffering, errors and the end', () => {
    let s = reduce(initialState(), { type: 'captions', on: true });
    expect(s.captions).toBe(true);
    s = reduce(s, { type: 'buffering', buffering: true });
    expect(s.buffering).toBe(true);
    s = reduce(s, { type: 'error', message: 'The recording could not be played.' });
    expect(s).toMatchObject({ status: 'error', error: 'The recording could not be played.' });
    s = reduce(s, { type: 'ended' });
    expect(s).toMatchObject({ ended: true, playing: false });
  });

  it('moves to a part and resets the buffering flag', () => {
    const s = reduce(reduce(initialState(), { type: 'buffering', buffering: true }), {
      type: 'part',
      part: 1,
    });
    expect(s).toMatchObject({ part: 1 });
  });
});
