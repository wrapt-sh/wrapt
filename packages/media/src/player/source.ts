/**
 * The SourceAdapter of ADR-0024: hls.js where `Hls.isSupported()` (loaded on demand, so only a
 * Meetings detail pays for it), native HLS otherwise. Captions are our own `<track>`s, so hls.js
 * neither renders nor parses subtitle tracks.
 */
export interface SourceAdapter {
  /**
   * Starts playing `url` in `video` from `startTime` seconds. Resolves when the source is set up
   * (not when it has played); `onFatal` hears an error the adapter could not recover from, with
   * the HTTP status when a request was refused (403: the grants expired, ADR-0024).
   */
  attach(
    video: HTMLVideoElement,
    url: string,
    startTime: number,
    onFatal: (message: string, status?: number) => void,
  ): Promise<void>;
  detach(): void;
}

const NATIVE = 'application/vnd.apple.mpegurl';

type HlsInstance = import('hls.js').default;

/** hls.js when the browser supports Media Source Extensions, else native HLS. */
export function createSourceAdapter(): SourceAdapter {
  let hls: HlsInstance | undefined;
  let epoch = 0;
  let native: { video: HTMLVideoElement; seek: () => void } | undefined;
  const detach = (): void => {
    epoch += 1;
    if (native) {
      native.video.removeEventListener('loadedmetadata', native.seek);
      native = undefined;
    }
    if (hls) {
      hls.destroy();
      hls = undefined;
    }
  };
  return {
    detach,
    async attach(video, url, startTime, onFatal) {
      detach();
      const mine = epoch;
      const { default: Hls, Events, ErrorTypes } = await import('hls.js');
      if (mine !== epoch) return;
      if (Hls.isSupported()) {
        const instance = new Hls({
          startPosition: startTime,
          autoStartLoad: true,
          // No blob: worker: the SPA's CSP (ADR-0020) names `media-src blob:` but no `worker-src`.
          enableWorker: false,
          enableWebVTT: false,
          enableIMSC1: false,
          enableCEA708Captions: false,
          renderTextTracksNatively: false,
        });
        hls = instance;
        let retried = false;
        instance.on(Events.ERROR, (_event, data) => {
          // Segments, playlists and keys are 403 when the grants have expired; the player
          // fetches the manifest again instead of retrying with the same URLs.
          if (data.response?.code === 403) {
            onFatal('The recording could not be played.', 403);
            return;
          }
          if (!data.fatal) return;
          if (data.type === ErrorTypes.NETWORK_ERROR && !retried) {
            retried = true;
            instance.startLoad();
          } else if (data.type === ErrorTypes.MEDIA_ERROR) {
            instance.recoverMediaError();
          } else {
            onFatal('The recording could not be played.');
          }
        });
        instance.loadSource(url);
        instance.attachMedia(video);
        return;
      }
      if (video.canPlayType(NATIVE) !== '') {
        const seek = (): void => {
          // An obsolete attachment (detached or replaced meanwhile) must not seek.
          if (mine !== epoch) return;
          if (startTime > 0) video.currentTime = startTime;
        };
        native = { video, seek };
        video.addEventListener('loadedmetadata', seek, { once: true });
        video.src = url;
        return;
      }
      onFatal('This browser cannot play the recording.');
    },
  };
}
