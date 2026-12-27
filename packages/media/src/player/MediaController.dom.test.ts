import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { installFakeMedia, type FakeMedia } from '../test/fake-media';
import { MediaController, type ControllerPart, type SourceAdapter } from './index';

const PARTS: ControllerPart[] = [
  { offsetMs: 0, durationMs: 600_000, hls: 'https://media.example/p1/master.m3u8' },
  { offsetMs: 600_000, durationMs: 420_000, hls: 'https://media.example/p2/master.m3u8' },
];

let media: FakeMedia;
let attached: { url: string; start: number }[];
const source: SourceAdapter = {
  attach: (_video, url, start) => {
    attached.push({ url, start });
    return Promise.resolve();
  },
  detach: () => undefined,
};
beforeEach(() => {
  media = installFakeMedia(600);
  attached = [];
});
afterEach(() => {
  media.restore();
});

function setup(): { controller: MediaController; video: HTMLVideoElement } {
  const controller = new MediaController({ createSource: () => source });
  const video = document.createElement('video');
  controller.bind(video);
  controller.setParts(PARTS);
  return { controller, video };
}

describe('a recording of several parts', () => {
  it('starts on the first part and reports time on the playback clock', () => {
    const { controller, video } = setup();
    expect(attached).toEqual([{ url: 'https://media.example/p1/master.m3u8', start: 0 }]);
    expect(controller.getState().duration).toBe(1020);
    media.setTime(video, 42);
    expect(controller.getState().time).toBe(42);
  });

  it('plays the next part when one ends, and reports its time after the first part', async () => {
    const { controller, video } = setup();
    video.dispatchEvent(new Event('ended'));
    expect(attached[1]).toEqual({ url: 'https://media.example/p2/master.m3u8', start: 0 });
    expect(controller.getState().part).toBe(1);
    await vi.waitFor(() => {
      expect(media.played).toHaveLength(1);
    });
    media.setTime(video, 30);
    expect(controller.getState().time).toBe(630);
    video.dispatchEvent(new Event('ended'));
    expect(controller.getState().ended).toBe(true);
  });

  it('a seek into another part loads that part at the part-local time', () => {
    const { controller } = setup();
    controller.seek(700);
    expect(attached[1]).toEqual({ url: 'https://media.example/p2/master.m3u8', start: 100 });
    expect(controller.getState().time).toBe(700);
  });

  it('a seek before the parts are known is kept and applied when they arrive', () => {
    const controller = new MediaController({ createSource: () => source });
    controller.seek(650);
    controller.bind(document.createElement('video'));
    controller.setParts(PARTS);
    expect(attached[0]).toEqual({ url: 'https://media.example/p2/master.m3u8', start: 50 });
  });
});

describe('refreshes_the_manifest_on_403_and_resumes', () => {
  const FRESH: ControllerPart[] = [
    { offsetMs: 0, durationMs: 600_000, hls: 'https://media.example/p1/master.m3u8?sig=2' },
    { offsetMs: 600_000, durationMs: 420_000, hls: 'https://media.example/p2/master.m3u8?sig=2' },
  ];
  type Fatal = (message: string, status?: number) => void;
  let fatal: Fatal | undefined;
  const refreshing: SourceAdapter = {
    attach: (_video, url, start, onFatal) => {
      attached.push({ url, start });
      fatal = onFatal;
      return Promise.resolve();
    },
    detach: () => undefined,
  };
  function build(refresh: () => Promise<readonly ControllerPart[] | undefined>) {
    const controller = new MediaController({ createSource: () => refreshing, refresh });
    const video = document.createElement('video');
    controller.bind(video);
    controller.setParts(PARTS);
    return { controller, video };
  }

  it('refetches once, swaps the sources and resumes at the same time and play state', async () => {
    const refresh = vi.fn(() => Promise.resolve(FRESH));
    const { controller, video } = build(refresh);
    controller.seek(120);
    controller.play();
    media.setTime(video, 125);
    fatal?.('forbidden', 403);
    await vi.waitFor(() => {
      expect(attached.at(-1)).toEqual({
        url: 'https://media.example/p1/master.m3u8?sig=2',
        start: 125,
      });
    });
    expect(refresh).toHaveBeenCalledTimes(1);
    await vi.waitFor(() => {
      expect(media.played.length).toBeGreaterThanOrEqual(2);
    });
    expect(controller.getState().status).not.toBe('error');
  });

  it('stays paused when it was paused', async () => {
    const { controller, video } = build(() => Promise.resolve(FRESH));
    media.setTime(video, 30);
    fatal?.('forbidden', 403);
    await vi.waitFor(() => {
      expect(attached.at(-1)?.start).toBe(30);
    });
    expect(media.played).toHaveLength(0);
    expect(controller.getState().playing).toBe(false);
  });

  it('a second 403 in a row shows the error state', async () => {
    const refresh = vi.fn(() => Promise.resolve(FRESH));
    const { controller } = build(refresh);
    fatal?.('forbidden', 403);
    await vi.waitFor(() => {
      expect(attached).toHaveLength(2);
    });
    fatal?.('forbidden', 403);
    await vi.waitFor(() => {
      expect(controller.getState().status).toBe('error');
    });
    expect(refresh).toHaveBeenCalledTimes(1);
  });

  it('plays on after a refresh, so a later 403 refreshes again', async () => {
    const refresh = vi.fn(() => Promise.resolve(FRESH));
    const { controller, video } = build(refresh);
    fatal?.('forbidden', 403);
    await vi.waitFor(() => {
      expect(attached).toHaveLength(2);
    });
    media.setTime(video, 20);
    fatal?.('forbidden', 403);
    await vi.waitFor(() => {
      expect(attached).toHaveLength(3);
    });
    expect(refresh).toHaveBeenCalledTimes(2);
    expect(controller.getState().status).not.toBe('error');
  });

  it('shows the error state when the refetch has nothing', async () => {
    const { controller } = build(() => Promise.resolve(undefined));
    fatal?.('forbidden', 403);
    await vi.waitFor(() => {
      expect(controller.getState().status).toBe('error');
    });
  });

  it('a refetched manifest with new URLs resumes where playback was', () => {
    const { controller, video } = build(() => Promise.resolve(FRESH));
    media.setTime(video, 77);
    controller.setParts(FRESH);
    expect(attached.at(-1)).toEqual({
      url: 'https://media.example/p1/master.m3u8?sig=2',
      start: 77,
    });
  });
});

describe('moment events', () => {
  it('url_updates_on_pause_and_seek_only: the controller reports a moment on pause and on a seek, never per tick', () => {
    const { controller, video } = setup();
    const moments: number[] = [];
    controller.onMoment((seconds) => moments.push(seconds));
    media.setTime(video, 10);
    media.setTime(video, 11);
    media.setTime(video, 12);
    expect(moments).toEqual([]);
    controller.seek(200);
    expect(moments).toEqual([200]);
    media.setTime(video, 205);
    video.pause();
    expect(moments).toEqual([200, 205]);
  });
});
