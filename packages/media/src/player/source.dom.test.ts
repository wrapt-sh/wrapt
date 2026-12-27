import { describe, expect, it, vi } from 'vitest';

// Native HLS path: hls.js is loaded on demand and says it is unsupported.
vi.mock('hls.js', () => ({
  default: { isSupported: () => false },
  Events: {},
  ErrorTypes: {},
}));

const { createSourceAdapter } = await import('./source');

function nativeVideo(): HTMLVideoElement {
  const video = document.createElement('video');
  video.canPlayType = () => 'maybe';
  // jsdom does not implement media time: a plain property records what was set.
  Object.defineProperty(video, 'currentTime', { value: 0, writable: true });
  return video;
}

describe('native source adapter', () => {
  it('seeks to the start time on loadedmetadata while attached', async () => {
    const video = nativeVideo();
    const adapter = createSourceAdapter();
    await adapter.attach(video, 'https://media.example/a.m3u8', 12, vi.fn());
    video.dispatchEvent(new Event('loadedmetadata'));
    expect(video.currentTime).toBe(12);
  });

  it('does not seek after detach', async () => {
    const video = nativeVideo();
    const adapter = createSourceAdapter();
    await adapter.attach(video, 'https://media.example/a.m3u8', 12, vi.fn());
    adapter.detach();
    video.dispatchEvent(new Event('loadedmetadata'));
    expect(video.currentTime).toBe(0);
  });
});
