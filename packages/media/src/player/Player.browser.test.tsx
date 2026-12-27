import { cleanup, render, screen, waitFor } from '@testing-library/react';
import { userEvent } from 'vitest/browser';
import { afterEach, describe, expect, it } from 'vitest';
import { Player, usePlayerController, type PlayerPart } from './index';

/*
 * Real playback in Chromium: the committed HLS fixture (12 s, fMP4, H.264 + AAC, see
 * `__fixtures__/hls/README.md`) through hls.js and the player UI.
 */
const FX = '/src/player/__fixtures__/hls';
const PARTS: PlayerPart[] = [
  {
    id: 'fixture',
    offsetMs: 0,
    durationMs: 12_000,
    hls: `${FX}/master.m3u8`,
    hasVideo: true,
    captionsUrl: `${FX}/captions.vtt`,
    peaksUrl: `${FX}/peaks.json`,
    thumbsUrl: `${FX}/thumbs.vtt`,
  },
];

function Wrapt() {
  const controller = usePlayerController(PARTS);
  return (
    <Player
      controller={controller}
      parts={PARTS}
      gaps={[]}
      chapters={[{ playbackMs: 4000, title: 'Pricing test readout' }]}
      title="Pricing sync"
      participants={2}
      timelineUrl={`${FX}/timeline.json`}
    />
  );
}

afterEach(cleanup);

const video = (): HTMLVideoElement => {
  const el = document.querySelector('video');
  if (!el) throw new Error('no video');
  return el;
};
const seekTo = async (seconds: number): Promise<void> => {
  const el = video();
  el.currentTime = seconds;
  await waitFor(
    () => {
      expect(el.seeking).toBe(false);
      expect(Math.abs(el.currentTime - seconds)).toBeLessThan(0.6);
    },
    { timeout: 8000 },
  );
};

describe('the player plays the HLS fixture in Chromium', () => {
  it('loads, plays, seeks, changes rate and toggles captions', async () => {
    render(<Wrapt />);
    await waitFor(
      () => {
        expect(video().readyState).toBeGreaterThanOrEqual(2);
        expect(video().duration).toBeGreaterThan(11);
      },
      { timeout: 15_000 },
    );
    expect(screen.getByText('00:00 / 00:12')).toBeInTheDocument();

    // Plays: the clock moves.
    await userEvent.click(screen.getByRole('button', { name: /^play recording/i }));
    await waitFor(
      () => {
        expect(video().currentTime).toBeGreaterThan(0.5);
      },
      { timeout: 8000 },
    );
    await userEvent.click(screen.getByRole('button', { name: /^pause recording/i }));

    // Rate: 1.5x, pitch preserved.
    await userEvent.click(screen.getByRole('button', { name: /playback speed/i }));
    expect(video().playbackRate).toBe(1.5);
    expect(video().preservesPitch).toBe(true);

    // Seeks (through a segment boundary) and the time label follows.
    await seekTo(9);
    await waitFor(() => {
      expect(screen.getByText(/^00:09 \/ 00:12$/)).toBeInTheDocument();
    });

    // Captions: hidden by default; on, the cue at 5 s shows the speaker in bold.
    await seekTo(5);
    expect(document.querySelector('.wrapt-cap')).toBeNull();
    await userEvent.click(screen.getByRole('button', { name: /captions/i }));
    await waitFor(() => {
      const cap = document.querySelector('.wrapt-cap');
      expect(cap?.querySelector('b')?.textContent).toBe('Sofia Reyes');
      expect(cap?.textContent).toContain('The annual default won on checkout starts.');
    });
    await seekTo(1);
    await waitFor(() => {
      expect(document.querySelector('.wrapt-cap b')?.textContent).toBe('Maya Chen');
    });
    await seekTo(7.6);
    await waitFor(() => {
      expect(document.querySelector('.wrapt-cap')).toBeNull();
    });
    await userEvent.click(screen.getByRole('button', { name: /captions/i }));
    await seekTo(5);
    expect(document.querySelector('.wrapt-cap')).toBeNull();
  });
});
