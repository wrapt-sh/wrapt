import { waitFor } from '@testing-library/react';
import { beforeEach, expect, vi, type Mock } from 'vitest';

/**
 * A browser recognizer that runs on the device (ADR-0127): `processLocally` is an accessor on the
 * prototype, as in Chrome, and the statics answer like a device with the language pack. Shared by
 * the follow-up and new-thread composer tests (TC11).
 */
export class OnDeviceRecognizer {
  static instances: OnDeviceRecognizer[] = [];
  static available: Mock<() => Promise<string>> = vi.fn(() => Promise.resolve('available'));
  static install: Mock<() => Promise<boolean>> = vi.fn(() => Promise.resolve(true));
  private local = false;
  get processLocally(): boolean {
    return this.local;
  }
  set processLocally(value: boolean) {
    this.local = value;
  }
  lang = '';
  continuous = false;
  interimResults = false;
  maxAlternatives = 0;
  onresult: ((event: unknown) => void) | null = null;
  onerror: ((event: unknown) => void) | null = null;
  onend: (() => void) | null = null;
  start: Mock<() => void> = vi.fn();
  stop: Mock<() => void> = vi.fn(() => this.onend?.());
  abort: Mock<() => void> = vi.fn(() => this.onend?.());
  constructor() {
    OnDeviceRecognizer.instances.push(this);
  }
  /** One result per item: `[transcript, isFinal]`, the whole session each time. */
  emit(items: [string, boolean][]) {
    const results = items.map(([transcript, isFinal]) =>
      Object.assign([{ transcript }], { isFinal }),
    );
    this.onresult?.({ results });
  }
}

/** The window, to set or remove the browser's recognizer constructors. */
export const speechScope = window as unknown as Record<string, unknown>;

/** Call inside a `describe`: each test starts with the recognizer as `window.SpeechRecognition`. */
export function installOnDeviceRecognizer(): void {
  beforeEach(() => {
    OnDeviceRecognizer.instances = [];
    speechScope.SpeechRecognition = OnDeviceRecognizer;
    return () => {
      delete speechScope.SpeechRecognition;
      delete speechScope.webkitSpeechRecognition;
    };
  });
}

/** The recognizer that dictation started. */
export async function startedRecognizer(): Promise<OnDeviceRecognizer> {
  await waitFor(() => {
    expect(OnDeviceRecognizer.instances[0]?.start).toHaveBeenCalled();
  });
  const rec = OnDeviceRecognizer.instances[0];
  if (!rec) throw new Error('no recognizer');
  return rec;
}
