import { readFile } from 'node:fs/promises';
import { extname, resolve } from 'node:path';
import { expect, test, type Page } from '@playwright/test';
import { MAYA_STATE } from './support/users.ts';

/*
 * The Recording tab (CC3b S1). The development seed has no stored recording, and packaging one
 * needs the media container, so the browser stands in for the backend's media side: the meeting
 * answers `has_recording`, `GET .../media` returns a manifest, and the HLS, captions, peaks,
 * thumbnails and timeline come from the committed fixture of `@wrapt/media/player` (12 s,
 * fMP4, H.264 and AAC; see its README). Everything else is the real app on the seeded backend.
 */

test.use({ storageState: MAYA_STATE });

const FIXTURE = resolve(import.meta.dirname, '../../../packages/media/src/player/__fixtures__/hls');
const TYPES: Record<string, string> = {
  '.m3u8': 'application/vnd.apple.mpegurl',
  '.m4s': 'video/iso.segment',
  '.mp4': 'video/mp4',
  '.vtt': 'text/vtt',
  '.json': 'application/json',
  '.jpg': 'image/jpeg',
};
const GROWTH = 'Growth sync';

async function stubRecording(page: Page): Promise<void> {
  await page.route('**/e2e-media/**', async (route) => {
    const path = decodeURIComponent(new URL(route.request().url()).pathname).replace(
      /^.*\/e2e-media\//,
      '',
    );
    if (path.includes('..')) return route.abort();
    try {
      await route.fulfill({
        body: await readFile(resolve(FIXTURE, path)),
        contentType: TYPES[extname(path)] ?? 'application/octet-stream',
        headers: { 'Cache-Control': 'no-store' },
      });
    } catch {
      await route.fulfill({ status: 404 });
    }
  });
  // The meeting itself, with its recording flag on.
  await page.route(
    (url) => /\/api\/v1\/meetings\/M-\d+$/.test(url.pathname),
    async (route) => {
      const response = await route.fetch();
      if (route.request().method() !== 'GET' || !response.ok()) return route.fulfill({ response });
      const detail = (await response.json()) as Record<string, unknown>;
      await route.fulfill({ response, json: { ...detail, has_recording: true } });
    },
  );
  // The Calls list too. The data layer merges a list row of the same version into the meeting's
  // cached detail (`partialRows`, `data/write-ledger.ts`), so a list that still says
  // `has_recording: false` can overwrite the stubbed detail, depending on which read lands last.
  // The real backend answers the same flag in both (`read.rs`); the stub must do the same.
  await page.route(
    (url) => url.pathname === '/api/v1/meetings',
    async (route) => {
      const response = await route.fetch();
      if (route.request().method() !== 'GET' || !response.ok()) return route.fulfill({ response });
      const list = (await response.json()) as { items?: Record<string, unknown>[] };
      const items = list.items?.map((row) => ({ ...row, has_recording: true }));
      await route.fulfill({ response, json: { ...list, ...(items ? { items } : {}) } });
    },
  );
  await page.route(
    (url) => /\/api\/v1\/meetings\/M-\d+\/media$/.test(url.pathname),
    async (route) => {
      const started = '2026-10-20T08:00:00Z';
      const ended = '2026-10-20T08:00:12Z';
      const part = {
        recording_id: '018f0000-0000-7000-8000-000000000001',
        started_at: started,
        ended_at: ended,
        offset_ms: 0,
        duration_ms: 12_000,
        has_audio: true,
        has_video: true,
        hls: '/e2e-media/master.m3u8',
        waveform: '/e2e-media/peaks.json',
        thumbnails: '/e2e-media/thumbs.vtt',
        captions: [{ lang: 'en', url: '/e2e-media/captions.vtt' }],
      };
      await route.fulfill({
        json: {
          ref: 'M-0',
          status: { audio: 'ready', video: 'ready', captions: 'ready' },
          duration_ms: 12_000,
          clock: {
            transcript_started_at: started,
            parts: [
              {
                recording_id: part.recording_id,
                started_at: started,
                ended_at: ended,
                offset_ms: 0,
                duration_ms: 12_000,
              },
            ],
          },
          parts: [part],
          sources: [
            {
              id: 'primary',
              role: 'primary',
              recording_id: part.recording_id,
              hls: part.hls,
              audio: true,
            },
          ],
          gaps: [],
          captions: part.captions,
          chapters: [
            { title: 'Pricing readout', start_ms: 0, playback_ms: 0 },
            { title: 'Decision', start_ms: 8000, playback_ms: 8000 },
          ],
          timeline: '/e2e-media/timeline.json',
        },
      });
    },
  );
}

const seconds = (page: Page) =>
  page.locator('video').evaluate((v: HTMLVideoElement) => v.currentTime);

async function openRecording(page: Page): Promise<void> {
  await stubRecording(page);
  await page.goto('/meetings');
  await page.getByRole('region', { name: 'Calls' }).getByRole('link', { name: GROWTH }).click();
  await expect(page).toHaveURL(/\/meetings\/M-\d+/);
  await page.getByRole('tab', { name: 'Recording' }).click();
  await expect(page.locator('video')).toBeVisible();
  await expect
    .poll(() => page.locator('video').evaluate((v: HTMLVideoElement) => v.readyState))
    .toBeGreaterThanOrEqual(2);
}

test('@MTG-FR-20 the Recording tab shows, plays and seeks by chapter', async ({ page }) => {
  await openRecording(page);
  await expect(page.getByRole('tab', { name: 'Recording' })).toHaveAttribute(
    'aria-selected',
    'true',
  );
  await expect(page.getByText('00:00 / 00:12')).toBeVisible();

  await page.getByRole('button', { name: 'Play recording' }).click();
  await expect.poll(() => seconds(page)).toBeGreaterThan(0.5);
  await page.getByRole('button', { name: 'Pause recording' }).click();

  await page.getByRole('button', { name: /Decision/ }).click();
  await expect.poll(() => seconds(page)).toBeGreaterThan(7.5);
  await expect(page.getByText(/^00:0[89] \/ 00:12$/)).toBeVisible();
});

test('@MTG-FR-22 captions toggle with the CC button and show the speaker', async ({ page }) => {
  await openRecording(page);
  await page.locator('video').evaluate((v: HTMLVideoElement) => {
    v.currentTime = 5;
  });
  await expect(page.locator('.wrapt-cap')).toHaveCount(0);
  await page.getByRole('button', { name: 'Captions' }).click();
  await expect(page.locator('.wrapt-cap b')).toHaveText('Sofia Reyes');
  await expect(page.locator('.wrapt-cap')).toContainText('annual default');
  await page.getByRole('button', { name: 'Captions' }).click();
  await expect(page.locator('.wrapt-cap')).toHaveCount(0);
});

test('@MTG-FR-53 a ?t= deep link opens the Recording tab 3 s before the moment', async ({
  page,
}) => {
  await stubRecording(page);
  await page.goto('/meetings');
  await page.getByRole('region', { name: 'Calls' }).getByRole('link', { name: GROWTH }).click();
  await expect(page).toHaveURL(/\/meetings\/M-\d+/);
  const key = new URL(page.url()).pathname.split('/').pop() ?? '';
  await page.goto(`/meetings/${key}?t=10`);
  await expect(page.getByRole('tab', { name: 'Recording' })).toHaveAttribute(
    'aria-selected',
    'true',
  );
  await expect(page.locator('video')).toBeVisible();
  await expect.poll(() => seconds(page), { timeout: 15_000 }).toBeCloseTo(7, 0);
});
