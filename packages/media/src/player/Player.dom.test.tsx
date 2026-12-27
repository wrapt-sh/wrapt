import { act, cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { installFakeMedia, type FakeMedia } from '../test/fake-media';
import { Player, usePlayerController, type PlayerPart, type SourceAdapter } from './index';

const PARTS: PlayerPart[] = [
  {
    id: 'part-1',
    offsetMs: 0,
    durationMs: 60_000,
    hls: 'https://media.example/p1/master.m3u8',
    hasVideo: true,
    peaksUrl: '/p1/peaks.json',
    thumbsUrl: '/p1/thumbs.vtt',
  },
];
const PEAKS = {
  version: 2,
  channels: 1,
  sample_rate: 8000,
  samples_per_pixel: 100,
  bits: 16,
  length: 4,
  data: [-100, 100, -5000, 5000, -20000, 20000, -300, 300],
};
const THUMBS = `WEBVTT

00:00:00.000 --> 00:00:10.000
thumbs/sprite_001.jpg#xywh=0,0,160,90

00:00:10.000 --> 00:00:20.000
thumbs/sprite_001.jpg#xywh=160,0,160,90
`;
const TIMELINE = {
  speaking: [{ speaker: 'Maya Chen', start_ms: 0, end_ms: 10_000 }],
  screen: [{ speaker: 'Sofia Reyes', start_ms: 20_000, end_ms: 30_000 }],
  presence: [],
};

const source: SourceAdapter = {
  attach: () => Promise.resolve(),
  detach: () => undefined,
};

function Wrapt({ hidden = false }: { hidden?: boolean }) {
  const controller = usePlayerController(PARTS, { createSource: () => source });
  return (
    <div>
      <input aria-label="Notes" />
      <button type="button">Elsewhere</button>
      <Player
        controller={controller}
        parts={PARTS}
        gaps={[]}
        chapters={[{ playbackMs: 15_000, title: 'Pricing test readout' }]}
        title="Pricing sync"
        participants={3}
        timelineUrl="/timeline.json"
        hidden={hidden}
      />
    </div>
  );
}

let media: FakeMedia;
beforeEach(() => {
  media = installFakeMedia(60);
  vi.stubGlobal(
    'fetch',
    vi.fn((url: string) => {
      const body = url.endsWith('peaks.json')
        ? JSON.stringify(PEAKS)
        : url.endsWith('timeline.json')
          ? JSON.stringify(TIMELINE)
          : THUMBS;
      return Promise.resolve(new Response(body, { status: 200 }));
    }),
  );
});
afterEach(() => {
  cleanup();
  media.restore();
  vi.unstubAllGlobals();
});

const video = (): HTMLVideoElement => {
  const el = document.querySelector('video');
  if (!el) throw new Error('no video');
  return el;
};

describe('overlays_follow_current_time', () => {
  it('shows the head count, then who is sharing a screen while a screen interval runs', async () => {
    render(<Wrapt />);
    expect(await screen.findByText('3 on the call')).toBeInTheDocument();
    expect(screen.getByText('REC')).toBeInTheDocument();
    expect(screen.getByText('Pricing sync')).toBeInTheDocument();
    act(() => {
      media.setTime(video(), 25);
    });
    expect(await screen.findByText('Sofia Reyes is sharing a screen')).toBeInTheDocument();
    act(() => {
      media.setTime(video(), 31);
    });
    expect(await screen.findByText('3 on the call')).toBeInTheDocument();
  });
});

describe('speed_cycles_and_preserves_pitch', () => {
  it('cycles 1x, 1.5x, 2x and back with preservesPitch on', async () => {
    const user = userEvent.setup();
    render(<Wrapt />);
    const speed = screen.getByRole('button', { name: /playback speed/i });
    expect(speed).toHaveTextContent('1×');
    await user.click(speed);
    expect(speed).toHaveTextContent('1.5×');
    expect(video().playbackRate).toBe(1.5);
    expect(video().preservesPitch).toBe(true);
    await user.click(speed);
    expect(speed).toHaveTextContent('2×');
    expect(video().playbackRate).toBe(2);
    await user.click(speed);
    expect(speed).toHaveTextContent('1×');
    expect(video().playbackRate).toBe(1);
    expect(video().preservesPitch).toBe(true);
  });
});

describe('keyboard_shortcuts', () => {
  const press = (key: string, target: Element = document.body, init: KeyboardEventInit = {}) => {
    fireEvent.keyDown(target, { key, ...init });
  };

  it('plays, pauses, skips, changes speed, toggles captions and full screen', async () => {
    render(<Wrapt />);
    const el = video();
    const stage = document.querySelector('.wrapt-stage') as HTMLElement;
    const fullscreen = vi.fn(() => Promise.resolve());
    stage.requestFullscreen = fullscreen;
    act(() => {
      media.setTime(el, 33);
    });
    press(' ');
    await waitFor(() => {
      expect(el.paused).toBe(false);
    });
    press('k');
    await waitFor(() => {
      expect(el.paused).toBe(true);
    });
    const at = el.currentTime;
    press('j');
    await waitFor(() => {
      expect(el.currentTime).toBeCloseTo(Math.max(0, at - 10));
    });
    press('l');
    press('l');
    await waitFor(() => {
      expect(el.currentTime).toBeCloseTo(Math.max(0, at - 10) + 20);
    });
    const t = el.currentTime;
    press('ArrowLeft');
    await waitFor(() => {
      expect(el.currentTime).toBeCloseTo(t - 5);
    });
    press('ArrowRight');
    await waitFor(() => {
      expect(el.currentTime).toBeCloseTo(t);
    });
    press('>', document.body, { shiftKey: true });
    await waitFor(() => {
      expect(el.playbackRate).toBe(1.5);
    });
    press('<', document.body, { shiftKey: true });
    await waitFor(() => {
      expect(el.playbackRate).toBe(1);
    });
    press('c');
    expect(await screen.findByRole('button', { name: /captions/i, pressed: true })).toBeVisible();
    press('f');
    expect(fullscreen).toHaveBeenCalled();
  });

  it('ignores keys typed in a field, on other controls and with a modifier', () => {
    render(<Wrapt />);
    const el = video();
    press(' ', screen.getByLabelText('Notes'));
    press('k', screen.getByLabelText('Notes'));
    press('k', screen.getByRole('button', { name: 'Elsewhere' }));
    press('k', document.body, { metaKey: true });
    expect(el.paused).toBe(true);
    expect(media.played).toHaveLength(0);
  });

  it('does nothing while the player is hidden behind another tab', () => {
    render(<Wrapt hidden />);
    press('k');
    expect(media.played).toHaveLength(0);
  });
});

describe('waveform_click_seeks_and_hover_shows_thumbnail', () => {
  const rect = (el: Element) => {
    el.getBoundingClientRect = () =>
      ({ left: 0, top: 0, width: 200, height: 34, right: 200, bottom: 34, x: 0, y: 0 }) as DOMRect;
  };

  it('draws the peaks and the chapter mark, seeks on click and previews on hover', async () => {
    render(<Wrapt />);
    const wave = await screen.findByRole('slider', { name: /recording position/i });
    await waitFor(() => {
      expect(wave.querySelectorAll('i').length).toBeGreaterThan(10);
    });
    expect(wave.querySelectorAll('.ch')).toHaveLength(1);
    rect(wave);
    fireEvent.pointerMove(wave, { clientX: 50, clientY: 10 });
    const tip = await screen.findByTestId('wave-tip');
    expect(tip).toHaveTextContent('00:15');
    await waitFor(() => {
      const thumb = screen.getByTestId('wave-thumb');
      expect(thumb.style.backgroundImage).toContain('/p1/thumbs/sprite_001.jpg');
      expect(thumb.style.backgroundPosition).toBe('-160px 0px');
    });
    fireEvent.pointerLeave(wave);
    expect(screen.queryByTestId('wave-tip')).toBeNull();
    fireEvent.click(wave, { clientX: 50, clientY: 10 });
    await waitFor(() => {
      expect(video().currentTime).toBeCloseTo(15);
    });
    expect(screen.getByText('00:15 / 01:00')).toBeInTheDocument();
  });
});
