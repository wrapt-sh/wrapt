import { useEffect, useState, useSyncExternalStore } from 'react';
import { partAt } from './clock';
import { createSourceAdapter, type SourceAdapter } from './source';

/** The speeds of the speed button (ADR-0024). */
export const RATES = [1, 1.5, 2] as const;
export type Rate = (typeof RATES)[number];

export const nextRate = (rate: Rate): Rate => RATES[(RATES.indexOf(rate) + 1) % RATES.length] ?? 1;
export const stepRate = (rate: Rate, direction: 1 | -1): Rate =>
  RATES[Math.min(RATES.length - 1, Math.max(0, RATES.indexOf(rate) + direction))] ?? 1;

/** One part as the controller plays it. Times in milliseconds on the part's own clocks. */
export interface ControllerPart {
  offsetMs: number;
  durationMs: number;
  hls: string;
}

export interface PlayerState {
  /** `idle` before parts are set, `loading` while the source starts, `ready`, or `error`. */
  status: 'idle' | 'loading' | 'ready' | 'error';
  playing: boolean;
  buffering: boolean;
  ended: boolean;
  /** Seconds on the playback clock. */
  time: number;
  /** Seconds: the parts back to back. */
  duration: number;
  rate: Rate;
  captions: boolean;
  part: number;
  fullscreen: boolean;
  error: string | undefined;
}

export type Action =
  | { type: 'loading' }
  | { type: 'loaded'; duration: number }
  | { type: 'time'; time: number }
  | { type: 'playing'; playing: boolean }
  | { type: 'buffering'; buffering: boolean }
  | { type: 'ended' }
  | { type: 'rate'; rate: Rate }
  | { type: 'captions'; on: boolean }
  | { type: 'part'; part: number }
  | { type: 'fullscreen'; on: boolean }
  | { type: 'error'; message: string };

export const initialState = (): PlayerState => ({
  status: 'idle',
  playing: false,
  buffering: false,
  ended: false,
  time: 0,
  duration: 0,
  rate: 1,
  captions: false,
  part: 0,
  fullscreen: false,
  error: undefined,
});

export function reduce(state: PlayerState, action: Action): PlayerState {
  switch (action.type) {
    case 'loading':
      return { ...state, status: 'loading', error: undefined };
    case 'loaded':
      return { ...state, status: 'ready', duration: action.duration, error: undefined };
    case 'time': {
      const max = state.duration > 0 ? state.duration : Number.POSITIVE_INFINITY;
      return { ...state, time: Math.min(max, Math.max(0, action.time)), ended: false };
    }
    case 'playing':
      return { ...state, playing: action.playing, ended: false };
    case 'buffering':
      return { ...state, buffering: action.buffering };
    case 'ended':
      return { ...state, playing: false, ended: true, buffering: false };
    case 'rate':
      return { ...state, rate: action.rate };
    case 'captions':
      return { ...state, captions: action.on };
    case 'part':
      return { ...state, part: action.part };
    case 'fullscreen':
      return { ...state, fullscreen: action.on };
    case 'error':
      return { ...state, status: 'error', error: action.message, playing: false, buffering: false };
  }
}

export interface ControllerOptions {
  createSource?: () => SourceAdapter;
  /**
   * Fetches the parts again with fresh grants. The controller calls it when a request is refused
   * with 403 (ADR-0024: "the player refreshes the manifest on a 403"), once; a second 403 in a row
   * is an error. `undefined` means the refetch failed.
   */
  refresh?: () => Promise<readonly ControllerPart[] | undefined>;
}

/** How far playback has to move after a refresh before a 403 counts as a new one. */
const RECOVERED_AFTER_SECONDS = 1;

/**
 * The headless player (ADR-0024): one per recording, a store of {@link PlayerState} and the commands
 * on it. The primary `<video>` is the clock. A recording of several parts plays them in sequence:
 * each part has its own HLS source, the controller loads the next when one ends and reports time on
 * the playback clock (the parts back to back).
 */
export class MediaController {
  private state = initialState();
  private readonly listeners = new Set<() => void>();
  private readonly createSource: () => SourceAdapter;
  private video: HTMLVideoElement | null = null;
  private stage: HTMLElement | null = null;
  private source: SourceAdapter | undefined;
  private parts: ControllerPart[] = [];
  private partKey = '';
  /** Where playback should start once parts and the element are both there (seconds). */
  private wanted = 0;
  private loadedPart = -1;
  private unbind: (() => void) | undefined;
  private refresh: ControllerOptions['refresh'];
  private refreshing = false;
  /** Set after a refresh until playback has moved on: the playback time of the refresh. */
  private refreshedAt: number | undefined;
  private readonly moments = new Set<(seconds: number) => void>();

  constructor(options: ControllerOptions = {}) {
    this.createSource = options.createSource ?? createSourceAdapter;
    this.refresh = options.refresh;
  }

  /** Replaces the refetch (the owner's latest one). */
  readonly setRefresh = (refresh: ControllerOptions['refresh']): void => {
    this.refresh = refresh;
  };

  /**
   * Hears the moments a URL may record: the time after a pause and after a seek, never per tick
   * (ADR-0024). Returns the unsubscribe.
   */
  readonly onMoment = (listener: (seconds: number) => void): (() => void) => {
    this.moments.add(listener);
    return () => {
      this.moments.delete(listener);
    };
  };
  private emitMoment(seconds: number): void {
    for (const l of this.moments) l(seconds);
  }

  // --- store -----------------------------------------------------------------------------------
  readonly getState = (): PlayerState => this.state;
  readonly subscribe = (listener: () => void): (() => void) => {
    this.listeners.add(listener);
    return () => {
      this.listeners.delete(listener);
    };
  };
  private dispatch(action: Action): void {
    const next = reduce(this.state, action);
    if (next === this.state) return;
    this.state = next;
    for (const l of this.listeners) l();
  }

  // --- wiring ----------------------------------------------------------------------------------
  /** The element the UI renders; called with `null` when it unmounts. */
  readonly bind = (video: HTMLVideoElement | null): void => {
    if (video === this.video) return;
    this.unbind?.();
    this.unbind = undefined;
    this.video = video;
    if (!video) return;
    this.unbind = this.listen(video);
    video.playbackRate = this.state.rate;
    video.preservesPitch = true;
    this.loadAt(this.wanted, false);
  };

  /** The element to put in fullscreen (the stage). */
  readonly setStage = (stage: HTMLElement | null): void => {
    this.stage = stage;
  };

  get element(): HTMLVideoElement | null {
    return this.video;
  }

  /** Sets the parts to play. Identical parts are a no-op, so a refetched manifest does not restart. */
  setParts(parts: readonly ControllerPart[]): void {
    const key = JSON.stringify(parts.map((p) => [p.offsetMs, p.durationMs, p.hls]));
    if (key === this.partKey) return;
    // New sources for a recording that is loaded (fresh grants): resume at the same time and state.
    const resume = this.loadedPart >= 0;
    const playing = resume && this.video?.paused === false;
    this.partKey = key;
    this.parts = [...parts];
    const total = this.parts.reduce((n, p) => Math.max(n, p.offsetMs + p.durationMs), 0) / 1000;
    this.dispatch({ type: 'loaded', duration: total });
    this.dispatch({ type: 'loading' });
    this.loadedPart = -1;
    this.loadAt(this.wanted, playing);
  }

  /**
   * Captions or a sprite sheet was refused (403): fetch the grants again once. Unlike a refused
   * segment, a second refusal is not an error of the playback.
   */
  readonly refreshGrants = (): void => {
    this.forbidden(true);
  };

  /**
   * A request was refused (403): fetch the parts again once and resume. A second refusal before
   * playback has moved on shows the error state.
   */
  private forbidden(soft = false): void {
    if (this.refreshing) return;
    if (!this.refresh || this.refreshedAt !== undefined) {
      if (!soft) this.dispatch({ type: 'error', message: 'The recording could not be played.' });
      return;
    }
    this.refreshing = true;
    this.refreshedAt = this.wanted;
    void this.refresh()
      .then((fresh) => {
        if (!fresh || fresh.length === 0) throw new Error('no parts');
        // The URLs may be the same (a mock, a long grant): resume anyway.
        this.partKey = '';
        this.setParts(fresh);
      })
      .catch(() => {
        this.dispatch({ type: 'error', message: 'The recording could not be played.' });
      })
      .finally(() => {
        this.refreshing = false;
      });
  }

  destroy(): void {
    this.unbind?.();
    this.unbind = undefined;
    this.source?.detach();
    this.video = null;
    this.loadedPart = -1;
  }

  // --- commands --------------------------------------------------------------------------------
  readonly play = (): void => {
    const v = this.video;
    if (!v) return;
    if (this.state.ended) this.seek(0);
    void v.play().catch(() => {
      this.dispatch({ type: 'playing', playing: false });
    });
  };
  readonly pause = (): void => {
    this.video?.pause();
  };
  readonly toggle = (): void => {
    if (this.video?.paused === false) this.pause();
    else this.play();
  };

  /** Seeks to `seconds` on the playback clock (clamped); across parts, loads the part. */
  readonly seek = (seconds: number): void => {
    const total = this.state.duration;
    const t = Math.max(0, total > 0 ? Math.min(total, seconds) : seconds);
    this.wanted = t;
    this.dispatch({ type: 'time', time: t });
    this.emitMoment(t);
    if (this.parts.length === 0 || !this.video) return;
    const index = Math.min(partAt(this.parts, t * 1000), this.parts.length - 1);
    const part = this.parts[index];
    if (!part) return;
    const local = Math.max(0, t - part.offsetMs / 1000);
    if (index === this.loadedPart) {
      this.video.currentTime = local;
    } else {
      this.load(index, local, !this.video.paused);
    }
  };
  readonly skip = (delta: number): void => {
    this.seek(this.state.time + delta);
  };
  readonly setRate = (rate: Rate): void => {
    this.dispatch({ type: 'rate', rate });
    if (this.video) {
      this.video.preservesPitch = true;
      this.video.playbackRate = rate;
    }
  };
  readonly cycleRate = (): void => {
    this.setRate(nextRate(this.state.rate));
  };
  readonly stepRate = (direction: 1 | -1): void => {
    this.setRate(stepRate(this.state.rate, direction));
  };
  readonly setCaptions = (on: boolean): void => {
    this.dispatch({ type: 'captions', on });
  };
  readonly toggleCaptions = (): void => {
    this.setCaptions(!this.state.captions);
  };
  readonly toggleFullscreen = (): void => {
    if (document.fullscreenElement) {
      void document.exitFullscreen();
    } else {
      void this.stage?.requestFullscreen();
    }
  };

  // --- internals -------------------------------------------------------------------------------
  /** Loads the part that plays at a playback time, starting at its part-local time. */
  private loadAt(seconds: number, autoplay: boolean): void {
    const index = Math.min(partAt(this.parts, seconds * 1000), this.parts.length - 1);
    const part = this.parts[index];
    if (part) this.load(index, Math.max(0, seconds - part.offsetMs / 1000), autoplay);
  }

  private load(index: number, local: number, autoplay: boolean): void {
    const video = this.video;
    const part = this.parts[index];
    if (!video || !part) return;
    this.loadedPart = index;
    this.dispatch({ type: 'part', part: index });
    this.dispatch({ type: 'loading' });
    this.source?.detach();
    this.source ??= this.createSource();
    const source = this.source;
    void source
      .attach(video, part.hls, local, (message, status) => {
        if (this.loadedPart !== index || this.video !== video) return;
        if (status === 403) this.forbidden();
        else this.dispatch({ type: 'error', message });
      })
      .then(() => {
        if (this.loadedPart !== index || this.video !== video) return;
        this.dispatch({ type: 'loaded', duration: this.state.duration });
        if (autoplay) void video.play().catch(() => undefined);
      })
      .catch(() => {
        this.dispatch({ type: 'error', message: 'The recording could not be played.' });
      });
  }

  private listen(video: HTMLVideoElement): () => void {
    const offset = (): number => (this.parts[this.loadedPart]?.offsetMs ?? 0) / 1000;
    const on = (name: string, fn: () => void): [string, () => void] => {
      video.addEventListener(name, fn);
      return [name, fn];
    };
    const handlers = [
      on('timeupdate', () => {
        if (this.loadedPart < 0) return;
        this.wanted = offset() + video.currentTime;
        this.dispatch({ type: 'time', time: this.wanted });
        if (
          this.refreshedAt !== undefined &&
          this.wanted - this.refreshedAt >= RECOVERED_AFTER_SECONDS
        )
          this.refreshedAt = undefined;
      }),
      on('seeked', () => {
        if (this.loadedPart < 0) return;
        this.wanted = offset() + video.currentTime;
        this.dispatch({ type: 'time', time: this.wanted });
      }),
      on('play', () => {
        this.dispatch({ type: 'playing', playing: true });
      }),
      on('playing', () => {
        this.dispatch({ type: 'playing', playing: true });
        this.dispatch({ type: 'buffering', buffering: false });
      }),
      on('pause', () => {
        this.dispatch({ type: 'playing', playing: false });
        // The part ends with a pause event too; that is not a moment to keep.
        if (this.loadedPart >= 0 && !video.ended) this.emitMoment(this.wanted);
      }),
      on('waiting', () => {
        this.dispatch({ type: 'buffering', buffering: true });
      }),
      on('canplay', () => {
        this.dispatch({ type: 'buffering', buffering: false });
      }),
      on('ended', () => {
        const next = this.loadedPart + 1;
        const part = this.parts[next];
        if (part) this.load(next, 0, true);
        else this.dispatch({ type: 'ended' });
      }),
      // A native element cannot say why: a refused grant is the likeliest, so try fresh ones once.
      on('error', () => {
        this.forbidden();
      }),
    ];
    const fullscreen = (): void => {
      this.dispatch({
        type: 'fullscreen',
        on: this.stage !== null && document.fullscreenElement === this.stage,
      });
    };
    document.addEventListener('fullscreenchange', fullscreen);
    return () => {
      for (const [name, fn] of handlers) video.removeEventListener(name, fn);
      document.removeEventListener('fullscreenchange', fullscreen);
    };
  }
}

/** One controller for the life of the component; parts are handed to it when they change. */
export function usePlayerController(
  parts: readonly { offsetMs: number; durationMs: number; hls: string }[] | undefined,
  options?: ControllerOptions,
): MediaController {
  const [controller] = useState(() => new MediaController(options));
  // `refresh` is read at the time of a 403, so it always sees the latest manifest query.
  const refresh = options?.refresh;
  useEffect(() => {
    controller.setRefresh(refresh);
  }, [controller, refresh]);
  useEffect(() => {
    if (parts && parts.length > 0) controller.setParts(parts);
  }, [controller, parts]);
  useEffect(
    () => () => {
      controller.destroy();
    },
    [controller],
  );
  return controller;
}

/** A value of the state (a primitive, so the snapshot is stable); re-renders only when it changes. */
export function useControllerState<T extends string | number | boolean | undefined>(
  controller: MediaController,
  select: (state: PlayerState) => T,
): T {
  return useSyncExternalStore(controller.subscribe, () => select(controller.getState()));
}
