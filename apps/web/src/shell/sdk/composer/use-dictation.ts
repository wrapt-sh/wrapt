import { useCallback, useEffect, useLayoutEffect, useRef, useState, type RefObject } from 'react';
import { notify } from '../../../data/notify';

/*
 * Dictation runs on the device (ADR-0127). It uses only the unprefixed `SpeechRecognition` with
 * `processLocally = true`: audio and text never leave the browser. Safari's prefixed recognizer
 * cannot require on-device processing, so it is never read and Safari gets no button. There is
 * no cloud fallback: where the check fails, the button is hidden.
 *
 * TypeScript's DOM lib does not declare these types, so the minimal shapes live here.
 */
type Availability = 'unavailable' | 'downloadable' | 'downloading' | 'available';

interface RecognitionOptions {
  langs: string[];
  processLocally: true;
  quality: 'dictation';
}

interface RecognitionResult {
  readonly isFinal: boolean;
  readonly [index: number]: { readonly transcript: string } | undefined;
}

interface RecognitionResultEvent {
  readonly results: {
    readonly length: number;
    readonly [index: number]: RecognitionResult | undefined;
  };
}

interface Recognizer {
  processLocally: boolean;
  lang: string;
  continuous: boolean;
  interimResults: boolean;
  maxAlternatives: number;
  onresult: ((event: RecognitionResultEvent) => void) | null;
  onerror: ((event: { readonly error: string }) => void) | null;
  onend: (() => void) | null;
  start: () => void;
  stop: () => void;
  abort: () => void;
}

export interface RecognizerClass {
  new (): Recognizer;
  available: (options: RecognitionOptions) => Promise<Availability>;
  install: (options: RecognitionOptions) => Promise<boolean>;
}

/** The unprefixed recognizer class when it can be told to run on the device, else undefined. */
export function onDeviceRecognizer(scope: object = globalThis): RecognizerClass | undefined {
  const Ctor = (scope as { SpeechRecognition?: unknown }).SpeechRecognition;
  if (typeof Ctor !== 'function') return undefined;
  if (!('processLocally' in (Ctor.prototype as object))) return undefined;
  const statics = Ctor as { available?: unknown; install?: unknown };
  if (typeof statics.available !== 'function' || typeof statics.install !== 'function') {
    return undefined;
  }
  return Ctor as RecognizerClass;
}

export interface Dictation {
  /** On-device recognition can run here (check done, status is available, downloadable or downloading). */
  supported: boolean;
  listening: boolean;
  /** The language pack is being installed after a click. */
  preparing: boolean;
  /** The greyed, not yet final part of `value` while listening: [start, end). */
  interim: { start: number; end: number } | undefined;
  /** Start, or stop when listening. Call it from the click handler (install needs the user activation). */
  toggle: () => void;
  /** Stop listening; words still being recognised are finished and land in the box. */
  stop: () => void;
  /** Stop listening and drop whatever is still being recognised (the message is being sent). */
  cancel: () => void;
}

export interface DictationOptions {
  textarea: RefObject<HTMLTextAreaElement | null>;
  /** The box's value; the composer owns it. */
  value: string;
  /** The hook writes the box only through this. */
  onChange: (next: string, caret: number) => void;
  /** Default `navigator.language`, else `en-US`. */
  lang?: string;
  /** When it turns true while listening: abort. `toggle` does nothing while it is true. */
  disabled?: boolean;
}

type Status = 'unknown' | Availability;

export function useDictation(options: DictationOptions): Dictation {
  const { textarea, value, onChange, disabled = false } = options;
  const resolvedLang =
    options.lang ?? ((typeof navigator !== 'undefined' && navigator.language) || 'en-US');

  const [status, setStatus] = useState<Status>('unknown');
  const [listening, setListening] = useState(false);
  const [preparing, setPreparing] = useState(false);
  const [interim, setInterim] = useState<{ start: number; end: number } | undefined>();

  // Closures go stale, so the live values sit in refs.
  const valueRef = useRef(value);
  const onChangeRef = useRef(onChange);
  const statusRef = useRef<Status>('unknown');
  const recRef = useRef<Recognizer | null>(null);
  const lastWritten = useRef<string | undefined>(undefined);
  const pendingCaret = useRef<number | null>(null);
  const disabledRef = useRef(disabled);
  const mounted = useRef(true);
  const checkId = useRef(0);
  /** Bumped by `cancel`: an install still pending from an earlier click then starts nothing. */
  const request = useRef(0);
  useLayoutEffect(() => {
    valueRef.current = value;
    onChangeRef.current = onChange;
    disabledRef.current = disabled;
  });

  const updateStatus = useCallback((next: Status) => {
    statusRef.current = next;
    setStatus(next);
  }, []);

  const check = useCallback(() => {
    const Ctor = onDeviceRecognizer();
    const id = ++checkId.current;
    if (!Ctor) return;
    Ctor.available({ langs: [resolvedLang], processLocally: true, quality: 'dictation' }).then(
      (result) => {
        if (mounted.current && id === checkId.current) updateStatus(result);
      },
      () => {
        if (mounted.current && id === checkId.current) updateStatus('unavailable');
      },
    );
  }, [resolvedLang, updateStatus]);

  useEffect(() => {
    mounted.current = true;
    check();
    return () => {
      mounted.current = false;
    };
  }, [check]);

  const finish = useCallback(() => {
    recRef.current = null;
    pendingCaret.current = null;
    if (!mounted.current) return;
    setListening(false);
    setInterim(undefined);
  }, []);

  const start = useCallback(
    (Ctor: RecognizerClass) => {
      if (disabledRef.current) return;
      const el = textarea.current;
      const current = valueRef.current;
      const selStart = el?.selectionStart ?? current.length;
      const selEnd = el?.selectionEnd ?? current.length;
      const before = current.slice(0, selStart);
      const after = current.slice(selEnd);

      let r: Recognizer;
      try {
        r = new Ctor();
      } catch {
        notify({ title: 'Could not start dictation' });
        return;
      }
      r.processLocally = true;
      // A browser that ignores the write would recognise in the cloud; never start (ADR-0127).
      if (!readsLocal(r)) {
        updateStatus('unavailable');
        return;
      }
      r.lang = resolvedLang;
      r.continuous = true;
      r.interimResults = true;
      r.maxAlternatives = 1;

      const isCurrent = () => recRef.current === r;
      r.onresult = (event) => {
        if (!isCurrent()) return;
        const final: string[] = [];
        const pending: string[] = [];
        for (let i = 0; i < event.results.length; i++) {
          const result = event.results[i];
          if (!result) continue;
          const text = result[0]?.transcript.trim();
          if (text) (result.isFinal ? final : pending).push(text);
        }
        const spoken = final.join(' ');
        const pendingText = pending.join(' ');
        const middle = [spoken, pendingText].filter(Boolean).join(' ');
        const lead = middle && before !== '' && !/\s$/.test(before) ? ' ' : '';
        const trail = middle && after !== '' && !/^\s/.test(after) ? ' ' : '';
        const next = before + lead + middle + trail + after;
        const caret = (before + lead + middle).length;
        setInterim(pendingText ? { start: caret - pendingText.length, end: caret } : undefined);
        lastWritten.current = next;
        pendingCaret.current = caret;
        onChangeRef.current(next, caret);
        // The value may not change (same text), so place the caret now as well.
        if (valueRef.current === next) placeCaret(textarea.current, caret);
      };
      r.onerror = (event) => {
        if (!isCurrent()) return;
        switch (event.error) {
          case 'not-allowed':
            notify({
              title: 'Dictation needs the microphone',
              description: 'Allow the microphone for this site in the browser settings.',
            });
            break;
          case 'audio-capture':
            notify({ title: 'No microphone found' });
            break;
          case 'service-not-allowed':
          case 'language-not-supported':
            notify({
              title: 'Dictation stopped',
              description: 'Speech recognition on this device is not ready. Try again.',
            });
            check();
            break;
          case 'no-speech':
          case 'aborted':
            break;
          default:
            notify({ title: 'Dictation stopped' });
        }
      };
      // Words still interim stay in the box as ordinary text.
      r.onend = () => {
        if (isCurrent()) finish();
      };

      recRef.current = r;
      lastWritten.current = current;
      try {
        r.start();
      } catch {
        recRef.current = null;
        notify({ title: 'Could not start dictation' });
        return;
      }
      setListening(true);
      el?.focus({ preventScroll: true });
    },
    [check, finish, resolvedLang, textarea, updateStatus],
  );

  const toggle = useCallback(() => {
    const r = recRef.current;
    if (r) {
      r.stop();
      return;
    }
    if (preparing || disabled) return;
    const Ctor = onDeviceRecognizer();
    if (!Ctor) return;
    if (statusRef.current === 'available') {
      start(Ctor);
      return;
    }
    // Install needs the user activation of this click, so nothing is awaited before it.
    setPreparing(true);
    const id = ++request.current;
    const at = valueRef.current;
    const current = () => mounted.current && id === request.current;
    Ctor.install({ langs: [resolvedLang], processLocally: true, quality: 'dictation' }).then(
      (ok) => {
        if (!current()) return;
        setPreparing(false);
        if (!ok) {
          updateStatus('unavailable');
          notify({ title: 'Dictation is not available on this device' });
          return;
        }
        updateStatus('available');
        // The click no longer stands if the person edited the box or it went off meanwhile.
        if (valueRef.current !== at || disabledRef.current) return;
        start(Ctor);
      },
      () => {
        if (!current()) return;
        setPreparing(false);
        notify({ title: 'Could not set up dictation', description: 'Try again.' });
      },
    );
  }, [disabled, preparing, resolvedLang, start, updateStatus]);

  const stop = useCallback(() => {
    recRef.current?.stop();
  }, []);

  // Detached first, so the recognizer's own `end` (and any late result) is ignored. A pending
  // install is dropped too: it will start nothing.
  const cancel = useCallback(() => {
    request.current++;
    if (mounted.current) setPreparing(false);
    const r = recRef.current;
    if (!r) return;
    recRef.current = null;
    r.abort();
    finish();
  }, [finish]);

  // An edit the hook did not write (typing, or the composer clearing after a send) ends dictation.
  // Layout, so no recognizer event can slip between the commit and this check.
  useLayoutEffect(() => {
    if (!recRef.current) return;
    if (value !== lastWritten.current) {
      cancel();
    } else if (pendingCaret.current !== null) {
      placeCaret(textarea.current, pendingCaret.current);
      pendingCaret.current = null;
    }
  }, [value, cancel, textarea]);

  useEffect(() => {
    if (disabled) cancel();
  }, [disabled, cancel]);

  useEffect(() => {
    if (!listening) return;
    const onKey = (event: KeyboardEvent) => {
      if (event.key !== 'Escape' || event.isComposing) return;
      event.preventDefault();
      event.stopPropagation();
      recRef.current?.stop();
    };
    window.addEventListener('keydown', onKey, true);
    return () => {
      window.removeEventListener('keydown', onKey, true);
    };
  }, [listening]);

  useEffect(() => {
    return () => {
      const r = recRef.current;
      recRef.current = null;
      r?.abort();
    };
  }, []);

  return {
    supported: status === 'available' || status === 'downloadable' || status === 'downloading',
    listening,
    preparing,
    interim,
    toggle,
    stop,
    cancel,
  };
}

function placeCaret(el: HTMLTextAreaElement | null, caret: number): void {
  if (el && el.value.length >= caret) el.setSelectionRange(caret, caret);
}

/** Reads the flag back through a function so TypeScript does not assume the write stuck. */
function readsLocal(r: Recognizer): boolean {
  return r.processLocally;
}
