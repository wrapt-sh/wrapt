import { vi, type Mock } from 'vitest';

/*
 * The on-device recognizer of the dictation tests (`shell/sdk/composer/dictation.test.tsx`), for
 * screens that use dictation (Home's box). Shaped like the browser's: `processLocally` lives on the
 * prototype, so `onDeviceRecognizer` accepts it. Install it with `installFakeRecognizer()` and remove
 * it with the function that returns.
 */
type Status = 'unavailable' | 'downloadable' | 'downloading' | 'available';

export class FakeRecognizer {
  static instances: FakeRecognizer[] = [];
  static available = vi.fn<(o: unknown) => Promise<Status>>();
  static install = vi.fn<(o: unknown) => Promise<boolean>>();
  private local = false;
  get processLocally(): boolean {
    return this.local;
  }
  set processLocally(v: boolean) {
    this.local = v;
  }
  lang = '';
  continuous = false;
  interimResults = false;
  maxAlternatives = 0;
  onresult: ((e: unknown) => void) | null = null;
  onerror: ((e: unknown) => void) | null = null;
  onend: (() => void) | null = null;
  start: Mock<() => void> = vi.fn();
  stop: Mock<() => void> = vi.fn(() => this.onend?.());
  abort: Mock<() => void> = vi.fn(() => this.onend?.());
  constructor() {
    FakeRecognizer.instances.push(this);
  }
  /** Delivers results: `[transcript, isFinal]` per result. */
  emit(items: [string, boolean][]) {
    const results = items.map(([transcript, isFinal]) =>
      Object.assign([{ transcript }], { isFinal }),
    );
    this.onresult?.({ results: Object.assign(results, { length: results.length }) });
  }
}

/** Puts the fake on `window.SpeechRecognition`; returns the cleanup. */
export function installFakeRecognizer(): () => void {
  const w = window as unknown as Record<string, unknown>;
  FakeRecognizer.instances = [];
  FakeRecognizer.available.mockReset().mockResolvedValue('available');
  FakeRecognizer.install.mockReset().mockResolvedValue(true);
  w.SpeechRecognition = FakeRecognizer;
  return () => {
    delete w.SpeechRecognition;
  };
}
