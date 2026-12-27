import { act, cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { useRef, useState } from 'react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { notify } from '@/data/notify';
import { DictationButton, DictationGhost } from './DictationButton';
import { useDictation } from './use-dictation';

vi.mock('@/data/notify', () => ({ notify: vi.fn() }));

type Status = 'unavailable' | 'downloadable' | 'downloading' | 'available';

/** A recognizer shaped like the browser's: `processLocally` lives on the prototype. */
class FakeRecognizer {
  static instances: FakeRecognizer[] = [];
  static available = vi.fn<(o: unknown) => Promise<Status>>();
  static install = vi.fn<(o: unknown) => Promise<boolean>>();
  /** Set to false to model a browser that ignores the write. */
  static honorsLocal = true;
  /** Set to true to model a constructor that throws (a browser that refuses the recognizer). */
  static refuses = false;
  private local = false;
  get processLocally(): boolean {
    return this.local;
  }
  set processLocally(v: boolean) {
    if (FakeRecognizer.honorsLocal) this.local = v;
  }
  lang = '';
  continuous = false;
  interimResults = false;
  maxAlternatives = 0;
  onresult: ((e: unknown) => void) | null = null;
  onerror: ((e: unknown) => void) | null = null;
  onend: (() => void) | null = null;
  start = vi.fn();
  stop = vi.fn(() => this.onend?.());
  abort = vi.fn(() => this.onend?.());
  constructor() {
    if (FakeRecognizer.refuses) throw new DOMException('refused', 'NotAllowedError');
    FakeRecognizer.instances.push(this);
  }
  emit(items: [string, boolean][]) {
    const results = items.map(([transcript, isFinal]) =>
      Object.assign([{ transcript }], { isFinal }),
    );
    this.onresult?.({ results: Object.assign(results, { length: results.length }) });
  }
}

function Harness({ initial = '', disabled = false }: { initial?: string; disabled?: boolean }) {
  const [value, setValue] = useState(initial);
  const ref = useRef<HTMLTextAreaElement>(null);
  const dictation = useDictation({
    textarea: ref,
    value,
    disabled,
    lang: 'en-US',
    onChange: (next) => {
      setValue(next);
    },
  });
  return (
    <div className="relative">
      <textarea
        ref={ref}
        aria-label="Message"
        value={value}
        onChange={(e) => {
          setValue(e.target.value);
        }}
      />
      <DictationGhost dictation={dictation} value={value} textarea={ref} />
      <DictationButton dictation={dictation} />
    </div>
  );
}

const w = window as unknown as Record<string, unknown>;
let fetchSpy: { mockRestore: () => void } & ReturnType<typeof vi.fn>;

beforeEach(() => {
  FakeRecognizer.instances = [];
  FakeRecognizer.honorsLocal = true;
  FakeRecognizer.refuses = false;
  FakeRecognizer.available.mockReset().mockResolvedValue('available');
  FakeRecognizer.install.mockReset().mockResolvedValue(true);
  vi.mocked(notify).mockClear();
  w.SpeechRecognition = FakeRecognizer;
  fetchSpy = vi.spyOn(globalThis, 'fetch');
});

afterEach(() => {
  cleanup();
  delete w.SpeechRecognition;
  delete w.webkitSpeechRecognition;
  fetchSpy.mockRestore();
});

const dictate = () => screen.queryByRole('button', { name: 'Dictate' });
const box = () => screen.getByLabelText<HTMLTextAreaElement>('Message');
const settle = () => act(() => Promise.resolve());

async function startAt(initial: string, from: number, to: number) {
  const user = userEvent.setup();
  render(<Harness initial={initial} />);
  const button = await screen.findByRole('button', { name: 'Dictate' });
  box().setSelectionRange(from, to);
  await user.click(button);
  await waitFor(() => {
    expect(FakeRecognizer.instances[0]?.start).toHaveBeenCalled();
  });
  const rec = FakeRecognizer.instances[0];
  if (!rec) throw new Error('no recognizer was created');
  return { user, rec };
}

describe('dictation', () => {
  describe('hides the button without on-device recognition', () => {
    it('without any recognizer', async () => {
      delete w.SpeechRecognition;
      render(<Harness />);
      await settle();
      expect(dictate()).toBeNull();
    });

    it('with only a prefixed recognizer (Safari)', async () => {
      delete w.SpeechRecognition;
      w.webkitSpeechRecognition = class {
        start() {}
        stop() {}
      };
      render(<Harness />);
      await settle();
      expect(dictate()).toBeNull();
    });

    it('without the processLocally accessor', async () => {
      const available = vi.fn().mockResolvedValue('available');
      const NoLocal = Object.assign(function NoLocal() {}, { available, install: vi.fn() });
      w.SpeechRecognition = NoLocal;
      render(<Harness />);
      await settle();
      expect(available).not.toHaveBeenCalled();
      expect(dictate()).toBeNull();
    });

    it('when the language is unavailable', async () => {
      FakeRecognizer.available.mockResolvedValue('unavailable');
      render(<Harness />);
      await settle();
      expect(dictate()).toBeNull();
    });

    it('when the check rejects', async () => {
      FakeRecognizer.available.mockRejectedValue(new Error('nope'));
      render(<Harness />);
      await settle();
      expect(dictate()).toBeNull();
    });

    it.each<Status>(['available', 'downloadable'])('shows it when %s', async (status) => {
      FakeRecognizer.available.mockResolvedValue(status);
      render(<Harness />);
      expect(await screen.findByRole('button', { name: 'Dictate' })).toBeTruthy();
      expect(FakeRecognizer.available).toHaveBeenCalledWith({
        langs: ['en-US'],
        processLocally: true,
        quality: 'dictation',
      });
    });
  });

  describe('puts interim and final text at the caret', () => {
    it('inserts words between the surrounding text', async () => {
      const { rec } = await startAt('Hello world', 5, 5);
      expect(rec.processLocally).toBe(true);
      expect(rec.continuous).toBe(true);
      expect(rec.interimResults).toBe(true);
      expect(rec.lang).toBe('en-US');

      act(() => {
        rec.emit([['big', false]]);
      });
      expect(box().value).toBe('Hello big world');
      const interim = () => document.querySelector('[data-interim]');
      expect(interim()?.textContent).toBe('big');
      expect(interim()?.className).toContain('text-fg-3');
      // The box's own text is hidden while the overlay repeats it with the interim words greyed.
      expect(box().style.color).toBe('transparent');
      expect(box().selectionStart).toBe(9);

      act(() => {
        rec.emit([
          ['big', true],
          ['blue', false],
        ]);
      });
      expect(box().value).toBe('Hello big blue world');
      expect(interim()?.textContent).toBe('blue');

      act(() => {
        rec.emit([
          ['big', true],
          ['blue', true],
        ]);
      });
      expect(box().value).toBe('Hello big blue world');
      expect(interim()).toBeNull();
      expect(box().style.color).toBe('');
      expect(fetchSpy).not.toHaveBeenCalled();
    });

    it('replaces a selection', async () => {
      const { rec } = await startAt('Hello world', 0, 5);
      act(() => {
        rec.emit([['Goodbye', true]]);
      });
      expect(box().value).toBe('Goodbye world');
    });
  });

  describe('stops on Esc', () => {
    it('on Escape, without other listeners seeing the key', async () => {
      const { user, rec } = await startAt('', 0, 0);
      const seen = vi.fn();
      document.addEventListener('keydown', seen);
      await user.keyboard('{Escape}');
      document.removeEventListener('keydown', seen);
      expect(rec.stop).toHaveBeenCalledTimes(1);
      expect(seen).not.toHaveBeenCalled();
      const idle = await screen.findByRole('button', { name: 'Dictate' });
      expect(idle.getAttribute('aria-pressed')).toBe('false');
    });

    it('keeps the listening colour under the pointer', async () => {
      await startAt('', 0, 0);
      const button = screen.getByRole('button', { name: 'Stop dictation' });
      expect(button.className).toContain('text-bad-ink');
      expect(button.className).toContain('hover:text-bad-ink');
    });

    it('on a second click', async () => {
      const { user, rec } = await startAt('', 0, 0);
      await user.click(screen.getByRole('button', { name: 'Stop dictation' }));
      expect(rec.stop).toHaveBeenCalled();
    });
  });

  describe('language pack', () => {
    it('installs on the first click when the browser masks it', async () => {
      FakeRecognizer.available.mockResolvedValue('downloadable');
      let finish: (ok: boolean) => void = () => {};
      FakeRecognizer.install.mockReturnValue(new Promise((r) => (finish = r)));
      render(<Harness />);
      const button = await screen.findByRole('button', { name: 'Dictate' });
      // Synchronously inside the click: install() needs the click's user activation.
      fireEvent.click(button);
      expect(FakeRecognizer.install).toHaveBeenCalledWith({
        langs: ['en-US'],
        processLocally: true,
        quality: 'dictation',
      });
      expect(FakeRecognizer.instances).toHaveLength(0);
      await act(() => {
        finish(true);
        return Promise.resolve();
      });
      await waitFor(() => {
        expect(FakeRecognizer.instances[0]?.start).toHaveBeenCalled();
      });
    });

    describe('a pending install starts nothing', () => {
      let finish: (ok: boolean) => void = () => {};
      beforeEach(() => {
        FakeRecognizer.available.mockResolvedValue('downloadable');
        FakeRecognizer.install.mockReturnValue(new Promise((r) => (finish = r)));
      });
      const resolve = () =>
        act(() => {
          finish(true);
          return Promise.resolve();
        });

      it('once the box is off', async () => {
        const view = render(<Harness />);
        fireEvent.click(await screen.findByRole('button', { name: 'Dictate' }));
        expect(FakeRecognizer.install).toHaveBeenCalled();
        view.rerender(<Harness disabled />);
        await resolve();
        expect(FakeRecognizer.instances).toHaveLength(0);
      });

      it('after the person types', async () => {
        const user = userEvent.setup();
        render(<Harness />);
        fireEvent.click(await screen.findByRole('button', { name: 'Dictate' }));
        await user.type(box(), 'x');
        await resolve();
        expect(FakeRecognizer.instances).toHaveLength(0);
        expect(screen.getByRole('button', { name: 'Dictate' })).toBeEnabled();
      });

      it('after the composer is gone', async () => {
        const view = render(<Harness />);
        fireEvent.click(await screen.findByRole('button', { name: 'Dictate' }));
        view.unmount();
        await resolve();
        expect(FakeRecognizer.instances).toHaveLength(0);
      });
    });

    it('hides the button when the install fails', async () => {
      FakeRecognizer.available.mockResolvedValue('downloadable');
      FakeRecognizer.install.mockResolvedValue(false);
      const user = userEvent.setup();
      render(<Harness />);
      await user.click(await screen.findByRole('button', { name: 'Dictate' }));
      await waitFor(() => {
        expect(dictate()).toBeNull();
      });
      expect(FakeRecognizer.instances).toHaveLength(0);
      expect(notify).toHaveBeenCalledWith({ title: 'Dictation is not available on this device' });
    });
  });

  it('ends when the person types while dictating', async () => {
    const { user, rec } = await startAt('Hi', 2, 2);
    await user.type(box(), '!');
    expect(rec.abort).toHaveBeenCalled();
    expect(box().value).toBe('Hi!');
    expect(await screen.findByRole('button', { name: 'Dictate' })).toBeTruthy();
  });

  it('refuses to start when the browser ignores processLocally', async () => {
    FakeRecognizer.honorsLocal = false;
    const user = userEvent.setup();
    render(<Harness />);
    await user.click(await screen.findByRole('button', { name: 'Dictate' }));
    expect(FakeRecognizer.instances[0]?.start).not.toHaveBeenCalled();
    await waitFor(() => {
      expect(dictate()).toBeNull();
    });
  });

  it('says so when the browser refuses to create a recognizer', async () => {
    FakeRecognizer.refuses = true;
    const user = userEvent.setup();
    render(<Harness />);
    await user.click(await screen.findByRole('button', { name: 'Dictate' }));
    expect(notify).toHaveBeenCalledWith({ title: 'Could not start dictation' });
    expect(screen.getByRole('button', { name: 'Dictate' })).toHaveAttribute(
      'aria-pressed',
      'false',
    );
  });

  it('shows an error from the browser and ends dictation', async () => {
    const { rec } = await startAt('', 0, 0);
    act(() => {
      rec.onerror?.({ error: 'not-allowed' });
      rec.onend?.();
    });
    expect(notify).toHaveBeenCalledWith(
      expect.objectContaining({ title: 'Dictation needs the microphone' }),
    );
    expect(await screen.findByRole('button', { name: 'Dictate' })).toBeTruthy();
  });
});
