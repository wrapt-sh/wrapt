import { afterEach, expect, it, vi } from 'vitest';
import type { TerminalSession } from './terminal';

let session: TerminalSession | undefined;
afterEach(() => {
  session?.dispose();
  session = undefined;
  document.body.replaceChildren();
  vi.restoreAllMocks();
});

it('ignores OSC 52 clipboard writes and queries in the real xterm parser', async () => {
  // jsdom uses the DOM renderer; real WebGL and its context-loss path run in Chromium.
  vi.spyOn(HTMLCanvasElement.prototype, 'getContext').mockReturnValue(null);
  const { mountTerminal } = await import('./terminal');
  const clipboard = { writeText: vi.fn(), readText: vi.fn() };
  Object.defineProperty(navigator, 'clipboard', { configurable: true, value: clipboard });
  const element = document.createElement('div');
  document.body.append(element);
  const onInput = vi.fn();
  session = mountTerminal(element, {
    onInput,
    onLink: vi.fn(),
    onLinkHover: vi.fn(),
    screenReaderMode: false,
  });
  await new Promise<void>((resolve) => {
    session?.terminal.write(
      '\u001b]52;c;aW5qZWN0ZWQ=\u0007\u001b]52;c;?\u0007safe output',
      resolve,
    );
  });
  expect(clipboard.writeText).not.toHaveBeenCalled();
  expect(clipboard.readText).not.toHaveBeenCalled();
  expect(onInput).not.toHaveBeenCalled();
  expect(session.terminal.buffer.active.getLine(0)?.translateToString(true)).toBe('safe output');
});
