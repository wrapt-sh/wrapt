/**
 * A copy of `packages/media/src/test/fake-media.ts` (that one is not exported).
 * jsdom has no media pipeline: `play()`, `pause()` and the clock are stubs. This gives
 * HTMLMediaElement the small state machine the player needs, so DOM tests can drive time.
 */
export interface FakeMedia {
  /** Moves the clock and fires `timeupdate`, as a playing element would. */
  setTime(video: HTMLMediaElement, seconds: number): void;
  restore(): void;
  played: HTMLMediaElement[];
}

type Store = {
  time: number;
  duration: number;
  paused: boolean;
  rate: number;
  pitch: boolean;
};
const stores = new WeakMap<HTMLMediaElement, Store>();
const store = (el: HTMLMediaElement): Store => {
  let s = stores.get(el);
  if (!s) {
    s = { time: 0, duration: 60, paused: true, rate: 1, pitch: false };
    stores.set(el, s);
  }
  return s;
};

export function installFakeMedia(duration = 60): FakeMedia {
  const proto = HTMLMediaElement.prototype;
  const saved = new Map<string, PropertyDescriptor | undefined>();
  const define = (name: string, descriptor: PropertyDescriptor): void => {
    saved.set(name, Object.getOwnPropertyDescriptor(proto, name));
    Object.defineProperty(proto, name, { configurable: true, ...descriptor });
  };
  const played: HTMLMediaElement[] = [];
  define('currentTime', {
    get(this: HTMLMediaElement) {
      return store(this).time;
    },
    set(this: HTMLMediaElement, v: number) {
      store(this).time = v;
      this.dispatchEvent(new Event('seeking'));
      this.dispatchEvent(new Event('seeked'));
      this.dispatchEvent(new Event('timeupdate'));
    },
  });
  define('duration', {
    get(this: HTMLMediaElement) {
      return store(this).duration === 60 ? duration : store(this).duration;
    },
  });
  define('paused', {
    get(this: HTMLMediaElement) {
      return store(this).paused;
    },
  });
  define('playbackRate', {
    get(this: HTMLMediaElement) {
      return store(this).rate;
    },
    set(this: HTMLMediaElement, v: number) {
      store(this).rate = v;
      this.dispatchEvent(new Event('ratechange'));
    },
  });
  define('preservesPitch', {
    get(this: HTMLMediaElement) {
      return store(this).pitch;
    },
    set(this: HTMLMediaElement, v: boolean) {
      store(this).pitch = v;
    },
  });
  define('play', {
    value(this: HTMLMediaElement) {
      store(this).paused = false;
      played.push(this);
      this.dispatchEvent(new Event('play'));
      this.dispatchEvent(new Event('playing'));
      return Promise.resolve();
    },
  });
  define('pause', {
    value(this: HTMLMediaElement) {
      store(this).paused = true;
      this.dispatchEvent(new Event('pause'));
    },
  });
  define('load', { value: () => undefined });
  return {
    played,
    setTime(video, seconds) {
      store(video).time = seconds;
      video.dispatchEvent(new Event('timeupdate'));
    },
    restore() {
      for (const [name, d] of saved) {
        if (d) Object.defineProperty(proto, name, d);
        else Reflect.deleteProperty(proto, name);
      }
    },
  };
}
