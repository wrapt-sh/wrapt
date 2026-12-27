import { screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { http, HttpResponse } from 'msw';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { mockMediaManifest } from '@/mocks/meetings';
import { open, server, setupMeetingsWorld } from './harness';
import { installFakeMedia, type FakeMedia } from './fake-media';

/*
 * The Recording tab over the real route tree and MSW (CC3b S1). jsdom plays nothing, so the
 * player's source adapter is a fake that records what it was asked to load, and the media element
 * gets a small clock (`fake-media.ts`). The real playback is tested in `@wrapt/media`.
 */
const sources = vi.hoisted(() => ({
  attached: [] as { url: string; start: number }[],
  fatal: undefined as ((message: string, status?: number) => void) | undefined,
}));
vi.mock('@wrapt/media/player', async (importOriginal) => ({
  ...(await importOriginal<typeof import('@wrapt/media/player')>()),
  createSourceAdapter: () => ({
    attach: (
      _video: HTMLVideoElement,
      url: string,
      start: number,
      onFatal: (message: string, status?: number) => void,
    ) => {
      sources.attached.push({ url, start });
      sources.fatal = onFatal;
      return Promise.resolve();
    },
    detach: () => undefined,
  }),
}));

setupMeetingsWorld();

let media: FakeMedia;
beforeEach(() => {
  media = installFakeMedia(2280);
  sources.attached.length = 0;
});
afterEach(() => {
  media.restore();
  vi.restoreAllMocks();
});

const tabs = async () => within(await screen.findByRole('tablist', { name: 'Meeting' }));
const names = async () => (await tabs()).getAllByRole('tab').map((t) => t.textContent);
const video = (): HTMLVideoElement => {
  const el = document.querySelector('video');
  if (!el) throw new Error('no video');
  return el;
};
const findVideo = async (): Promise<HTMLVideoElement> => {
  await waitFor(() => {
    expect(document.querySelector('video')).not.toBeNull();
  });
  return video();
};

describe('recording_tab_hidden_without_recording', () => {
  it('has no Recording tab for a meeting without a recording, and ?tab=recording falls back', async () => {
    await open('/meetings/M-41?tab=recording');
    expect(await names()).toEqual(['Summary', 'Transcript', 'Action items5']);
    expect((await tabs()).getByRole('tab', { name: 'Summary' })).toHaveAttribute(
      'aria-selected',
      'true',
    );
    expect(document.querySelector('video')).toBeNull();
  });

  it('shows Summary, Recording, Transcript, Action items in the mockup order when there is one', async () => {
    await open('/meetings/M-40');
    expect(await names()).toEqual(['Summary', 'Recording', 'Transcript', 'Action items2']);
    // The manifest is not read, and no video is mounted, until the tab is opened.
    expect(document.querySelector('video')).toBeNull();
  });
});

describe('the Recording tab', () => {
  it('mounts the player with the title, the head count and the chapters', async () => {
    await open('/meetings/M-40?tab=recording');
    const player = within(await screen.findByRole('region', { name: 'Recording' }));
    expect(player.getByText('Northwind: pilot week 3 check-in')).toBeVisible();
    expect(player.getByText('4 on the call')).toBeVisible();
    expect(player.getByRole('button', { name: /Shared dashboard/ })).toBeVisible();
    expect(await player.findByText('00:00 / 38:00')).toBeVisible();
    await waitFor(() => {
      expect(sources.attached[0]?.url).toContain('/mock-media/hls/master.m3u8');
    });
  });

  it('says it is being prepared until the video is ready', async () => {
    const base = mockMediaManifest('M-40');
    server.use(
      http.get('/api/v1/meetings/M-40/media', () =>
        HttpResponse.json({
          ...base,
          parts: [],
          sources: [],
          status: { ...base.status, video: 'processing' },
        }),
      ),
    );
    await open('/meetings/M-40?tab=recording');
    expect(await screen.findByText('The recording is being prepared')).toBeVisible();
    expect(document.querySelector('video')).toBeNull();
  });
});

describe('media_survives_tab_switch', () => {
  it('keeps the same media element, its position and its rate while other tabs show', async () => {
    const user = userEvent.setup();
    await open('/meetings/M-40?tab=recording');
    const el = await findVideo();
    await user.click(await screen.findByRole('button', { name: /playback speed/i }));
    media.setTime(el, 125);
    await screen.findByText('02:05 / 38:00');

    await user.click((await tabs()).getByRole('tab', { name: 'Transcript' }));
    expect(await screen.findByRole('tabpanel', { name: /^Transcript/ })).toBeVisible();
    expect(el.isConnected).toBe(true);
    expect(el.closest('.wrapt-player')).not.toBeVisible();

    await user.click((await tabs()).getByRole('tab', { name: 'Summary' }));
    await user.click((await tabs()).getByRole('tab', { name: 'Recording' }));
    expect(video()).toBe(el);
    expect(el.playbackRate).toBe(1.5);
    expect(await screen.findByText('02:05 / 38:00')).toBeVisible();
    // One source for the whole visit.
    expect(sources.attached).toHaveLength(1);
  });
});

describe('deep_link_seeks_t_minus_3', () => {
  it('opens the Recording tab and starts 3 s before the moment', async () => {
    await open('/meetings/M-40?t=140');
    expect((await tabs()).getByRole('tab', { name: 'Recording' })).toHaveAttribute(
      'aria-selected',
      'true',
    );
    await findVideo();
    await waitFor(() => {
      expect(sources.attached.at(-1)).toMatchObject({ start: 137 });
    });
    expect(await screen.findByText('02:17 / 38:00')).toBeVisible();
  });

  it('maps the transcript clock to the playback clock when the recording starts later', async () => {
    const base = mockMediaManifest('M-40');
    const part = base.parts[0];
    if (!part) throw new Error('fixture');
    const later = new Date(Date.parse(part.started_at) + 300_000).toISOString();
    const ends = new Date(Date.parse(later) + 600_000).toISOString();
    const shifted = { ...part, started_at: later, ended_at: ends, duration_ms: 600_000 };
    server.use(
      http.get('/api/v1/meetings/M-40/media', () =>
        HttpResponse.json({
          ...base,
          duration_ms: 600_000,
          parts: [shifted],
          clock: {
            ...base.clock,
            parts: [
              { ...base.clock.parts[0], started_at: later, ended_at: ends, duration_ms: 600_000 },
            ],
          },
          chapters: [],
        }),
      ),
    );
    // 6 minutes into the transcript is 1 minute into the recording: seek to 57 s.
    await open('/r/M-40@06:00');
    await findVideo();
    await waitFor(() => {
      expect(sources.attached.at(-1)).toMatchObject({ start: 57 });
    });
    expect(await screen.findByText('00:57 / 10:00')).toBeVisible();
  });
});

describe('the Summary chapters with a recording', () => {
  it('play from the chapter in the Recording tab', async () => {
    const user = userEvent.setup();
    await open('/meetings/M-40');
    const chapters = within(await screen.findByRole('region', { name: /Chapters/i }));
    expect(await screen.findByText('Open the recording at a chapter')).toBeVisible();
    await user.click(chapters.getByRole('link', { name: /Shared dashboard/ }));
    await findVideo();
    await waitFor(() => {
      expect(video().paused).toBe(false);
    });
    expect(video().currentTime).toBe(95);
    expect((await tabs()).getByRole('tab', { name: 'Recording' })).toHaveAttribute(
      'aria-selected',
      'true',
    );
  });
});

/** A manifest whose source URL carries the number of the read, as a new grant would. */
function signedManifests(expiresInMs: (read: number) => number) {
  let reads = 0;
  server.use(
    http.get('/api/v1/meetings/M-40/media', () => {
      reads += 1;
      const base = mockMediaManifest('M-40');
      return HttpResponse.json({
        ...base,
        parts: base.parts.map((p) => ({ ...p, hls: `${p.hls}?sig=${String(reads)}` })),
        expires_at: new Date(Date.now() + expiresInMs(reads)).toISOString(),
      });
    }),
  );
  return { reads: () => reads };
}

describe('refreshes_the_manifest_on_403_and_resumes', () => {
  it('refetches the manifest on a refused request and resumes at the same time', async () => {
    const world = signedManifests(() => 4 * 3_600_000);
    await open('/meetings/M-40?tab=recording');
    const el = await findVideo();
    await waitFor(() => {
      expect(sources.attached.at(-1)?.url).toContain('sig=1');
    });
    media.setTime(el, 90);
    sources.fatal?.('The recording could not be played.', 403);
    await waitFor(() => {
      expect(sources.attached.at(-1)).toMatchObject({ start: 90 });
    });
    expect(sources.attached.at(-1)?.url).toContain('sig=2');
    expect(world.reads()).toBe(2);
    expect(screen.queryByRole('alert')).toBeNull();
  });

  it('does not repeat the ?t= seek when the grants refresh during playback', async () => {
    const world = signedManifests(() => 4 * 3_600_000);
    await open('/meetings/M-40?t=140');
    const el = await findVideo();
    await waitFor(() => {
      expect(sources.attached.at(-1)).toMatchObject({ start: 137 });
    });
    // Uninterrupted playback: no pause, no seek, so the URL keeps ?t=140.
    media.setTime(el, 200);
    sources.fatal?.('The recording could not be played.', 403);
    await waitFor(() => {
      expect(world.reads()).toBe(2);
    });
    await waitFor(() => {
      expect(sources.attached.at(-1)?.url).toContain('sig=2');
    });
    expect(sources.attached.at(-1)).toMatchObject({ start: 200 });
    expect(el.currentTime).toBe(200);
  });

  it('shows the error state on a second 403 in a row', async () => {
    signedManifests(() => 4 * 3_600_000);
    await open('/meetings/M-40?tab=recording');
    await findVideo();
    sources.fatal?.('x', 403);
    await waitFor(() => {
      expect(sources.attached.at(-1)?.url).toContain('sig=2');
    });
    sources.fatal?.('x', 403);
    expect(await screen.findByText('The recording could not be played.')).toBeVisible();
  });

  it('refetches shortly before the manifest expires', async () => {
    const world = signedManifests((read) => (read === 1 ? 60_300 : 4 * 3_600_000));
    await open('/meetings/M-40?tab=recording');
    await findVideo();
    await waitFor(() => {
      expect(world.reads()).toBe(2);
    });
    await waitFor(() => {
      expect(sources.attached.at(-1)?.url).toContain('sig=2');
    });
  });
});

describe('url_updates_on_pause_and_seek_only', () => {
  it('writes ?t= with replace on pause and on a seek, never per tick, and does not re-seek', async () => {
    const user = userEvent.setup();
    const view = await open('/meetings/M-40?tab=recording');
    const { router } = view;
    const el = await findVideo();
    await waitFor(() => {
      expect(sources.attached).toHaveLength(1);
    });
    const length = router.history.length;
    const seeks = sources.attached.length;
    const t = (): unknown => (router.state.location.search as { t?: number }).t;

    media.setTime(el, 40);
    media.setTime(el, 41);
    media.setTime(el, 42);
    expect(t()).toBeUndefined();

    media.setTime(el, 125);
    el.dispatchEvent(new Event('pause'));
    await waitFor(() => {
      expect(t()).toBe(125);
    });
    expect((router.state.location.search as { tab?: string }).tab).toBe('recording');

    media.setTime(el, 300);
    expect(t()).toBe(125);

    await user.keyboard('{ArrowRight}');
    await waitFor(() => {
      expect(t()).toBe(Math.floor(el.currentTime));
    });
    expect(t()).not.toBe(125);
    // No history entry, no remount of the source, and the write did not seek by itself.
    expect(router.history.length).toBe(length);
    expect(sources.attached).toHaveLength(seeks);
    expect(video()).toBe(el);
  });
});

describe('url_write_keeps_the_tab', () => {
  it('pausing in the background keeps the Summary tab', async () => {
    const user = userEvent.setup();
    const { router } = await open('/meetings/M-40?tab=recording');
    const el = await findVideo();
    await user.click((await tabs()).getByRole('tab', { name: 'Summary' }));
    await waitFor(() => {
      expect((router.state.location.search as { tab?: string }).tab).toBeUndefined();
    });
    media.setTime(el, 125);
    el.dispatchEvent(new Event('pause'));
    await waitFor(() => {
      expect((router.state.location.search as { t?: number }).t).toBe(125);
    });
    expect((await tabs()).getByRole('tab', { name: 'Summary' })).toHaveAttribute(
      'aria-selected',
      'true',
    );
  });
});
