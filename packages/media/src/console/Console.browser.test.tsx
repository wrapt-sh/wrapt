import { render, screen, waitFor, within } from '@testing-library/react';
import { applyThemePreference } from '@wrapt/ui';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { Console } from './Console';
import { mountTerminal, type TerminalSession } from './terminal';
import { createDemoGateway } from '../test/demo-gateway';
import { ConsoleConnection } from './ConsoleConnection';

const disposals: (() => void)[] = [];
afterEach(() => {
  disposals.splice(0).forEach((dispose) => {
    dispose();
  });
  applyThemePreference('light', { persist: false });
  vi.restoreAllMocks();
});
function terminal() {
  const element = document.createElement('div');
  element.className = 'wrapt-console-term';
  element.style.width = '800px';
  document.body.append(element);
  const onInput = vi.fn();
  const session = mountTerminal(element, {
    onInput,
    onLink: vi.fn(),
    onLinkHover: vi.fn(),
    screenReaderMode: true,
  });
  disposals.push(() => {
    session.dispose();
    element.remove();
  });
  return { session, onInput, element };
}
async function write(session: TerminalSession, data: string) {
  await new Promise<void>((resolve) => {
    session.terminal.write(data, resolve);
  });
}

describe('real xterm in Chromium', () => {
  it('delivers the fake gateway binary output through the browser WebSocket', async () => {
    const gateway = createDemoGateway('mockup');
    const messages: unknown[] = [];
    const connection = new ConsoleConnection({
      threadKey: 'TH-1',
      getTicket: gateway.getTicket,
      createWebSocket: (url, protocol) => {
        const socket = new WebSocket(url, protocol);
        socket.addEventListener('message', (event: MessageEvent<unknown>) => {
          messages.push(event.data);
        });
        return socket;
      },
    });
    disposals.push(() => {
      connection.dispose();
      gateway.dispose();
    });
    const output = vi.fn();
    connection.on('output', output);
    connection.connect();
    await waitFor(() => {
      expect(messages.length).toBeGreaterThan(0);
    });
    expect(output).toHaveBeenCalled();
  });
  it('swallows OSC 52 clipboard writes and queries without writing the clipboard or sending input', async () => {
    const clipboard = vi.spyOn(navigator.clipboard, 'writeText').mockResolvedValue();
    const { session, onInput } = terminal();
    await write(session, '\u001b]52;c;aW5qZWN0ZWQ=\u0007\u001b]52;c;?\u0007safe output');
    expect(clipboard).not.toHaveBeenCalled();
    expect(onInput).not.toHaveBeenCalled();
    expect(session.terminal.buffer.active.getLine(0)?.translateToString(true)).toBe('safe output');
  });

  it('uses all addons, Unicode 11, screen reader mode, token colours and DOM fallback on context loss', async () => {
    const { session, element } = terminal();
    await write(session, 'hello from the terminal');
    expect(session.terminal.options.scrollback).toBe(5000);
    expect(session.terminal.options.screenReaderMode).toBe(true);
    expect(session.terminal.unicode.activeVersion).toBe('11');
    expect(session.search.findNext('hello')).toBe(true);
    expect(session.serialize.serialize()).toContain('hello from the terminal');
    expect(session.terminal.options.theme?.background).toBe(
      getComputedStyle(element).getPropertyValue('--term-bg').trim(),
    );
    element.dispatchEvent(new Event('webglcontextlost', { bubbles: true, cancelable: true }));
    expect(element.querySelector('.xterm')).not.toBeNull();
    expect(element.querySelector('.xterm-rows')).not.toBeNull();
    await write(session, '\r\nDOM fallback is alive');
    expect(session.serialize.serialize()).toContain('DOM fallback is alive');
    session.fit();
    const row = element.querySelector('.xterm-rows > div');
    if (!row) throw new Error('DOM terminal row missing');
    expect(Math.abs(parseFloat(getComputedStyle(row).height) - 19.2)).toBeLessThan(1);
    applyThemePreference('dark', { persist: false });
    await waitFor(() => {
      expect(session.terminal.options.theme?.background).toBe(
        getComputedStyle(element).getPropertyValue('--term-bg').trim(),
      );
    });
  });

  it.each(['light', 'dark'] as const)(
    'renders the mockup console in %s with real terminal bytes and exact box metrics',
    async (theme) => {
      applyThemePreference(theme, { persist: false });
      const gateway = createDemoGateway('interactive');
      disposals.push(() => {
        gateway.dispose();
      });
      const { container } = render(
        <div style={{ width: 800, height: 420, display: 'flex', flexDirection: 'column' }}>
          <Console threadKey="TH-1" getTicket={gateway.getTicket} screenReaderMode />
        </div>,
      );
      const pane = container.firstElementChild as HTMLElement;
      const term = screen.getByLabelText('Terminal');
      // xterm throttles its screen-reader tree to one update per second.
      await waitFor(
        () => {
          expect(term.querySelector('.xterm-accessibility')).toHaveTextContent(
            'Update(internal/gate/comment.go)',
          );
        },
        { timeout: 5000 },
      );
      const style = getComputedStyle(term);
      expect(style.padding).toBe('16px 22px');
      expect(style.borderRadius).toBe('0px');
      // The terminal fills the pane the host gives it, under the tab bar, not a fixed 340 px.
      expect(term.getBoundingClientRect().bottom).toBe(pane.getBoundingClientRect().bottom);
      expect(term.getBoundingClientRect().height).toBeGreaterThan(340);
      expect(style.fontSize).toBe('12px');
      expect(style.lineHeight).toBe('19.2px');
      expect(term.querySelector('.xterm-helper-textarea')).toHaveAccessibleName('Console input');
    },
  );

  /** The computed colour of a token, as the browser draws it. */
  function token(name: string) {
    const probe = document.createElement('div');
    probe.style.backgroundColor = `var(${name})`;
    document.body.append(probe);
    const value = getComputedStyle(probe).backgroundColor;
    probe.remove();
    return value;
  }

  it.each(['light', 'dark'] as const)(
    "draws the mockup's tab bar over the terminal in %s (OS5c-3, `.cn-*`)",
    async (theme) => {
      applyThemePreference(theme, { persist: false });
      const gateway = createDemoGateway('interactive');
      disposals.push(() => {
        gateway.dispose();
      });
      const { container } = render(
        <div style={{ width: 1100, height: 420, display: 'flex', flexDirection: 'column' }}>
          <Console threadKey="TH-1" getTicket={gateway.getTicket} agentLabel="Claude Code" />
        </div>,
      );
      const pane = container.firstElementChild as HTMLElement;
      await screen.findByRole('tab', { name: 'Setup failed' }, { timeout: 5000 });
      const bar = container.querySelector<HTMLElement>('.wrapt-console-bar');
      if (!bar) throw new Error('no tab bar');
      const barStyle = getComputedStyle(bar);
      expect(barStyle.height).toBe('40px');
      expect(token('--term-bar')).toBe(theme === 'light' ? 'rgb(27, 28, 32)' : 'rgb(18, 19, 21)');
      expect(barStyle.backgroundColor).toBe(token('--term-bar'));
      expect(barStyle.borderBottomColor).toBe(token('--term-line'));
      const agent = screen.getByRole('tab', { name: 'Claude Code' });
      const pill = agent.parentElement as HTMLElement;
      expect(getComputedStyle(pill).height).toBe('28px');
      expect(getComputedStyle(pill).width).toBe('176px');
      expect(getComputedStyle(pill).backgroundColor).toBe(token('--term-pill-on'));
      const shell = screen.getByRole('tab', { name: 'Shell' }).parentElement as HTMLElement;
      expect(getComputedStyle(shell).backgroundColor).toBe(token('--term-pill'));
      // The x shows on hover or focus only, and never on the agent's tab.
      const close = shell.querySelector<HTMLElement>('.wrapt-console-x');
      expect(close && getComputedStyle(close).display).toBe('none');
      screen.getByRole('tab', { name: 'Shell' }).focus();
      expect(close && getComputedStyle(close).display).toBe('grid');
      expect(pill.querySelector('.wrapt-console-x')).toBeNull();
      // The terminal fills the rest of the pane, right under the bar.
      const term = screen.getByRole('tabpanel', { name: 'Terminal' });
      expect(term.getBoundingClientRect().top).toBe(bar.getBoundingClientRect().bottom);
      expect(term.getBoundingClientRect().bottom).toBe(pane.getBoundingClientRect().bottom);
      // One avatar a person: @mo has two connections.
      expect(
        within(screen.getByRole('group', { name: 'Watching' })).getAllByRole('img'),
      ).toHaveLength(2);
    },
  );
});
