import { act, fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { readFileSync } from 'node:fs';
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest';
import { Console } from './Console';
import { connectCommand } from './connect-command';
import { fakeGateway } from '../test/gateway';
import type { TerminalCallbacks } from './terminal';
import type { StatusFrame } from './frames';

const terminal = vi.hoisted(() => ({
  write: vi.fn<(data: Uint8Array) => void>(),
  paste: vi.fn(),
  dispose: vi.fn(),
  focus: vi.fn(),
  fit: vi.fn(() => ({ cols: 80, rows: 24 })),
  setInputEnabled: vi.fn(),
  setScreenReaderMode: vi.fn(),
  input: vi.fn<(data: string | Uint8Array) => void>(),
  link: vi.fn<(url: string) => void>(),
  hover: vi.fn<(url: string | undefined) => void>(),
}));
vi.mock('./terminal', () => ({
  mountTerminal: vi.fn((_element: HTMLElement, options: TerminalCallbacks) => {
    terminal.input.mockImplementation(options.onInput);
    terminal.link.mockImplementation(options.onLink);
    terminal.hover.mockImplementation(options.onLinkHover);
    return terminal;
  }),
}));

const gateway = fakeGateway();
beforeAll(() => {
  gateway.server.listen({ onUnhandledFrame: 'error' });
});
afterAll(() => {
  gateway.server.close();
});
let resized: (() => void) | undefined;
const clipboard = { writeText: vi.fn<() => Promise<void>>(() => Promise.resolve()) };
beforeEach(() => {
  vi.clearAllMocks();
  Object.defineProperty(navigator, 'clipboard', { configurable: true, value: clipboard });
  vi.stubGlobal(
    'ResizeObserver',
    class {
      constructor(callback: () => void) {
        resized = callback;
      }
      observe() {}
      unobserve() {}
      disconnect() {}
    },
  );
  terminal.fit.mockReturnValue({ cols: 80, rows: 24 });
});
afterEach(() => {
  gateway.reset();
  vi.useRealTimers();
  vi.unstubAllGlobals();
});
async function open() {
  // CI runners are slow under load: allow the ticket request and socket open more than 1 s.
  await waitFor(
    () => {
      expect(terminal.setInputEnabled).toHaveBeenLastCalledWith(true);
    },
    { timeout: 5000 },
  );
}
function paste(text: string) {
  fireEvent.paste(screen.getByLabelText('Terminal'), {
    clipboardData: { getData: () => text },
  });
}

describe('console layout', () => {
  it('fills the pane: the terminal flexes and has no fixed 340 px height', () => {
    const css = readFileSync('src/console/console.css', 'utf8');
    const rule = (selector: string) =>
      new RegExp(`${selector.replace('.', '\\.')}\\s*\\{([^}]*)\\}`).exec(css)?.[1] ?? '';
    expect(css).not.toContain('340px');
    expect(rule('.wrapt-console-term')).toMatch(/flex:\s*1/);
    expect(rule('.wrapt-console-term')).toMatch(/min-height:\s*0/);
    expect(rule('.wrapt-console-stage')).toMatch(/flex:\s*1/);
  });
});

describe('mockup console', () => {
  it('has no connect bar without a connectCommand', async () => {
    render(<Console threadKey="TH-1" />);
    await open();
    expect(screen.queryByText('wrapt thread ssh TH-1')).toBeNull();
    expect(screen.queryByRole('button', { name: 'Copy' })).toBeNull();
  });

  it('shows the connectCommand; Copy writes it and the session note is gone (D14)', async () => {
    render(<Console threadKey="TH-1" connectCommand={connectCommand('TH-1')} />);
    await open();
    expect(screen.getByText('wrapt thread ssh TH-1').tagName).toBe('CODE');
    expect(screen.queryByText(/Chat and console are the same agent session/)).toBeNull();
    fireEvent.click(screen.getByRole('button', { name: 'Copy' }));
    await waitFor(() => {
      expect(clipboard.writeText).toHaveBeenCalledWith('wrapt thread ssh TH-1');
    });
  });

  it('copies an explicit connectCommand and disposes the terminal on unmount', async () => {
    const view = render(
      <Console
        threadKey="TH-1"
        connectCommand="wrapt thread ssh TH-1 --print-config"
        screenReaderMode
      />,
    );
    await open();
    expect(terminal.setScreenReaderMode).toHaveBeenCalledWith(true);
    fireEvent.click(screen.getByRole('button', { name: 'Copy' }));
    await waitFor(() => {
      expect(clipboard.writeText).toHaveBeenCalledWith('wrapt thread ssh TH-1 --print-config');
    });
    view.unmount();
    expect(terminal.dispose).toHaveBeenCalledOnce();
  });

  it('read-only shows a badge, blocks typing and pasting, and switches live via mode frames', async () => {
    render(<Console threadKey="TH-1" />);
    await open();
    gateway.send({ t: 'mode', readOnly: true });
    expect(await screen.findByText('Read-only')).toBeVisible();
    expect(terminal.setInputEnabled).toHaveBeenLastCalledWith(false);
    terminal.input('no input');
    paste('no paste');
    expect(terminal.paste).not.toHaveBeenCalled();
    expect(gateway.received.filter((data) => typeof data !== 'string')).toHaveLength(0);
    gateway.send({ t: 'mode', readOnly: false });
    await waitFor(() => expect(screen.queryByText('Read-only')).not.toBeInTheDocument());
  });

  it('debounces resize by 100 ms, sends changed sizes only, and never resizes read-only', async () => {
    render(<Console threadKey="TH-1" />);
    await open();
    await waitFor(() => {
      expect(gateway.received).toContain('{"t":"resize","cols":80,"rows":24}');
    });
    gateway.received.length = 0;
    vi.useFakeTimers();
    terminal.fit.mockReturnValue({ cols: 100, rows: 30 });
    resized?.();
    resized?.();
    await act(() => vi.advanceTimersByTimeAsync(99));
    expect(gateway.received).toEqual([]);
    await act(() => vi.advanceTimersByTimeAsync(1));
    expect(gateway.received).toEqual(['{"t":"resize","cols":100,"rows":30}']);
    resized?.();
    await act(() => vi.advanceTimersByTimeAsync(100));
    expect(gateway.received).toHaveLength(1);
    gateway.send({ t: 'mode', readOnly: true });
    await act(() => vi.advanceTimersByTimeAsync(0));
    terminal.fit.mockReturnValue({ cols: 120, rows: 40 });
    resized?.();
    await act(() => vi.advanceTimersByTimeAsync(100));
    expect(gateway.received).toHaveLength(1);
  });

  it('shows Reconnecting and connection lost with Retry; offline keys are dropped', async () => {
    render(<Console threadKey="TH-1" />);
    await open();
    vi.useFakeTimers();
    gateway.close();
    await act(() => vi.advanceTimersByTimeAsync(0));
    expect(screen.getByText('Reconnecting…')).toBeVisible();
    expect(screen.getByText('No connection to the terminal.')).toBeVisible();
    terminal.input('offline');
    fireEvent.click(screen.getByRole('button', { name: 'Retry' }));
    // Retry cancels the fake backoff timer synchronously. Restore real timers before the new
    // attempt schedules anything, so no timer of the reconnect is left on the stopped fake clock.
    vi.useRealTimers();
    await open();
    expect(gateway.tickets).toHaveLength(2);
    expect(gateway.received.filter((data) => typeof data !== 'string')).toEqual([]);
  });

  it('keeps the reason the server gave while it tries again, until the terminal is open', async () => {
    gateway.setTicketStatus(503, 'The terminal is starting. Try again in a moment.');
    render(<Console threadKey="TH-1" lostText="No connection while the runner is starting." />);
    const reason = 'The terminal is starting. Try again in a moment.';
    expect(await screen.findByText(reason)).toBeVisible();
    expect(screen.getByText('Reconnecting…')).toBeVisible();
    // The next answer comes without a word, from a proxy for example.
    gateway.setTicketStatus(502);
    await new Promise((resolve) => setTimeout(resolve, 600));
    expect(screen.getByText(reason)).toBeVisible();
    gateway.setTicketStatus(200);
    await open();
    expect(screen.queryByText(reason)).not.toBeInTheDocument();
    gateway.close();
    expect(await screen.findByText('No connection while the runner is starting.')).toBeVisible();
  });

  it('forgets the reason on Retry, and when the server refuses for good without one', async () => {
    gateway.setTicketStatus(503, 'The terminal is starting.');
    render(<Console threadKey="TH-1" />);
    expect(await screen.findByText('The terminal is starting.')).toBeVisible();
    gateway.setTicketStatus(404);
    fireEvent.click(screen.getByRole('button', { name: 'Retry' }));
    expect(screen.queryByText('The terminal is starting.')).not.toBeInTheDocument();
    expect(await screen.findByText('No connection to the terminal.')).toBeVisible();
    expect(screen.queryByText('Reconnecting…')).not.toBeInTheDocument();
  });

  it('says what the person can do, and asks again when the thread changes', async () => {
    gateway.setTicketStatus(409, 'The thread is not running (suspended).');
    const { rerender } = render(
      <Console threadKey="TH-1" retryOn="suspended" hint="Choose Resume in the thread's menu." />,
    );
    const both = "The thread is not running (suspended). Choose Resume in the thread's menu.";
    expect(await screen.findByText(both)).toBeVisible();
    gateway.setTicketStatus(200);
    rerender(<Console threadKey="TH-1" retryOn="idle" />);
    await open();
    expect(screen.queryByText(both)).not.toBeInTheDocument();
    // An open terminal is left alone.
    rerender(<Console threadKey="TH-1" retryOn="running" />);
    await new Promise((resolve) => setTimeout(resolve, 50));
    expect(gateway.tickets).toHaveLength(1);
  });

  it('shows connection lost after forbidden and Retry restarts', async () => {
    render(<Console threadKey="TH-1" />);
    await open();
    gateway.send({ t: 'error', code: 'forbidden' });
    expect(await screen.findByText('No connection to the terminal.')).toBeVisible();
    fireEvent.click(screen.getByRole('button', { name: 'Retry' }));
    await open();
    expect(gateway.tickets).toHaveLength(2);
  });

  it('shows why there is no terminal and stops trying; Retry asks again', async () => {
    gateway.setTicketStatus(409, 'Suspend the thread and resume it to have it now.');
    render(<Console threadKey="TH-1" />);
    expect(
      await screen.findByText('Suspend the thread and resume it to have it now.'),
    ).toBeVisible();
    expect(screen.queryByText('Reconnecting…')).not.toBeInTheDocument();
    gateway.setTicketStatus(200);
    fireEvent.click(screen.getByRole('button', { name: 'Retry' }));
    await open();
    expect(
      screen.queryByText('Suspend the thread and resume it to have it now.'),
    ).not.toBeInTheDocument();
  });

  it('shows Catching up until binary output resumes', async () => {
    render(<Console threadKey="TH-1" />);
    await open();
    gateway.send({ t: 'catching_up' });
    expect(await screen.findByText('Catching up')).toBeVisible();
    gateway.send(new TextEncoder().encode('redraw'));
    await waitFor(() => expect(screen.queryByText('Catching up')).not.toBeInTheDocument());
    expect(Array.from(terminal.write.mock.calls[0]?.[0] ?? [])).toEqual(
      Array.from(new TextEncoder().encode('redraw')),
    );
  });

  it('shows a full external URL and requires confirmation; opens with noopener', async () => {
    const openWindow = vi.spyOn(window, 'open').mockReturnValue(null);
    render(<Console threadKey="TH-1" />);
    await open();
    act(() => {
      terminal.link('https://docs.example/path?full=yes');
    });
    expect(await screen.findByRole('dialog')).toHaveTextContent(
      'https://docs.example/path?full=yes',
    );
    expect(openWindow).not.toHaveBeenCalled();
    fireEvent.click(screen.getByRole('button', { name: 'Cancel' }));
    expect(openWindow).not.toHaveBeenCalled();
    act(() => {
      terminal.link('https://docs.example/path?full=yes');
    });
    fireEvent.click(await screen.findByRole('button', { name: 'Open link' }));
    expect(openWindow).toHaveBeenCalledWith(
      'https://docs.example/path?full=yes',
      '_blank',
      'noopener',
    );
    openWindow.mockRestore();
  });

  it('opens app-host and subdomain links without confirmation and displays the full URL on hover', async () => {
    const openWindow = vi.spyOn(window, 'open').mockReturnValue(null);
    render(<Console threadKey="TH-1" />);
    await open();
    act(() => {
      terminal.hover('http://localhost:3000/docs?full=yes');
    });
    expect(screen.getByRole('tooltip')).toHaveTextContent('http://localhost:3000/docs?full=yes');
    act(() => {
      terminal.link('http://localhost:3000/docs?full=yes');
    });
    expect(screen.queryByRole('dialog')).not.toBeInTheDocument();
    expect(openWindow).toHaveBeenCalledWith(
      'http://localhost:3000/docs?full=yes',
      '_blank',
      'noopener',
    );
    openWindow.mockRestore();
  });

  it('allows small pastes with tabs; confirms more than five lines and control characters', async () => {
    render(<Console threadKey="TH-1" />);
    await open();
    paste('echo\thello\nworld');
    expect(terminal.paste).toHaveBeenCalledWith('echo\thello\nworld');
    terminal.paste.mockClear();
    paste('1\n2\n3\n4\n5\n6');
    expect(await screen.findByRole('dialog')).toHaveTextContent('Confirm paste');
    expect(terminal.paste).not.toHaveBeenCalled();
    fireEvent.click(screen.getByRole('button', { name: 'Cancel' }));
    paste('echo\u001bdanger');
    fireEvent.click(await screen.findByRole('button', { name: 'Paste' }));
    expect(terminal.paste).toHaveBeenCalledWith('echo\u001bdanger');
  });
});

/* The tab bar (OS5c-3 D3, mockup `cnBar`): it replaces the status row and "Console has the agent". */
describe('the tab bar', () => {
  const status = (extra: Partial<StatusFrame> = {}): StatusFrame => ({
    t: 'status',
    driver: 'console',
    windows: ['agent'],
    viewers: [{ user: '@mo', mode: 'interactive' }],
    ...extra,
  });
  const titles = () => screen.getAllByRole('tab').map((tab) => tab.textContent);
  /** The x of a pill: a pointer target only; the keyboard closes with Delete. */
  const closeOf = (title: string) => screen.queryByLabelText(`Close ${title}`);
  const add = () => screen.queryByRole('button', { name: 'New shell tab' });

  it("shows the agent's tab, with its name and mark, before the machine reports anything", async () => {
    render(
      <Console
        threadKey="TH-1"
        agentLabel="OpenCode"
        agentIcon={<svg data-testid="agent-mark" />}
      />,
    );
    const tab = await screen.findByRole('tab', { name: 'OpenCode' });
    expect(tab).toHaveAttribute('aria-selected', 'true');
    expect(tab).toHaveAttribute('title', 'OpenCode');
    expect(within(tab).getByTestId('agent-mark')).toBeInTheDocument();
    expect(screen.getByRole('tablist', { name: 'Console tabs' })).toContainElement(tab);
    expect(screen.getByRole('tabpanel', { name: 'Terminal' })).toBeInTheDocument();
    await open();
    gateway.send(status());
    await screen.findByRole('img', { name: '@mo: can type' });
    expect(screen.queryByText(/Driver/)).toBeNull();
    expect(screen.queryByText(/Sized by/)).toBeNull();
    expect(titles()).toEqual(['OpenCode']);
  });

  it('titles the tabs: the agent, Shell, Shell 2, Setup failed, and any other name as it is', async () => {
    render(<Console threadKey="TH-1" agentLabel="Codex" />);
    await open();
    gateway.send(
      status({
        windows: ['agent', 'shell', 'shell-2', 'setup', 'logs'],
        tabs: true,
        setup: 'failed',
      }),
    );
    await screen.findByRole('tab', { name: 'Shell 2' });
    expect(titles()).toEqual(['Codex', 'Shell', 'Shell 2', 'Setup failed', 'logs']);
    expect(screen.getByRole('tab', { name: 'Setup failed' }).parentElement).toHaveAttribute(
      'data-bad',
    );
    gateway.send(status({ windows: ['agent', 'setup'], tabs: true, setup: 'running' }));
    expect(await screen.findByRole('tab', { name: 'Setup' })).toBeInTheDocument();
    expect(screen.getByRole('tab', { name: 'Setup' }).parentElement).not.toHaveAttribute(
      'data-bad',
    );
  });

  it('gives the terminal the keyboard after + or a tab click, so typing goes to the shell', async () => {
    render(<Console threadKey="TH-1" agentLabel="Codex" />);
    await open();
    gateway.send(status({ windows: ['agent', 'shell'], tabs: true }));
    await screen.findByRole('tab', { name: 'Shell' });
    // A key typed with focus left on "+" would press it again (Space, Enter) and open more tabs.
    terminal.focus.mockClear();
    fireEvent.click(add() as HTMLElement);
    expect(terminal.focus).toHaveBeenCalledTimes(1);
    terminal.focus.mockClear();
    fireEvent.click(screen.getByRole('tab', { name: 'Shell' }));
    expect(terminal.focus).toHaveBeenCalledTimes(1);
  });

  it('gives the owner + and an x on shells and setup, never on the agent, and sends both', async () => {
    render(<Console threadKey="TH-1" agentLabel="Codex" />);
    await open();
    gateway.send(status({ windows: ['agent', 'shell', 'setup'], tabs: true }));
    await screen.findByRole('tab', { name: 'Shell' });
    expect(add()).toBeEnabled();
    expect(add()).toHaveAttribute('title', 'New shell tab');
    expect(add()?.closest('[role="tablist"]')).toBeNull();
    expect(closeOf('Shell')).toBeInTheDocument();
    expect(closeOf('Setup')).toBeInTheDocument();
    expect(closeOf('Codex')).toBeNull();
    fireEvent.click(add() as HTMLElement);
    fireEvent.click(closeOf('Shell') as HTMLElement);
    await waitFor(() => {
      expect(gateway.received).toEqual(
        expect.arrayContaining(['{"t":"window_open"}', '{"t":"window_close","name":"shell"}']),
      );
    });
    // The x closes; it does not select the tab it sits on.
    expect(gateway.received).not.toContain('{"t":"window","name":"shell"}');
  });

  it('offers neither + nor x to a read-only viewer, or on a machine without tabs', async () => {
    render(<Console threadKey="TH-1" />);
    await open();
    gateway.send(status({ windows: ['agent', 'shell', 'setup'] }));
    await screen.findByRole('tab', { name: 'Shell' });
    expect(add()).toBeNull();
    expect(closeOf('Shell')).toBeNull();
    gateway.send(status({ windows: ['agent', 'shell'], tabs: true }));
    await waitFor(() => {
      expect(add()).not.toBeNull();
    });
    gateway.send({ t: 'mode', readOnly: true });
    expect(await screen.findByText('Read-only')).toHaveAttribute(
      'title',
      'Only the thread’s owner can type here',
    );
    expect(add()).toBeNull();
    expect(closeOf('Shell')).toBeNull();
  });

  it('disables + at eight shells, with the reason as its tooltip', async () => {
    render(<Console threadKey="TH-1" />);
    await open();
    const shells = ['shell', 'shell-2', 'shell-3', 'shell-4', 'shell-5', 'shell-6', 'shell-7'];
    gateway.send(status({ windows: ['agent', ...shells], tabs: true }));
    await screen.findByRole('tab', { name: 'Shell 7' });
    expect(add()).not.toHaveAttribute('aria-disabled');
    gateway.send(status({ windows: ['agent', ...shells, 'shell-8'], tabs: true }));
    await screen.findByRole('tab', { name: 'Shell 8' });
    // aria-disabled, not disabled: the tooltip still shows and says why.
    expect(add()).toHaveAttribute('aria-disabled', 'true');
    expect(add()).toHaveAttribute('title', 'Close a tab to open another');
    fireEvent.click(add() as HTMLElement);
    expect(gateway.received).not.toContain('{"t":"window_open"}');
  });

  it('selects the tab the machine names, not only the one clicked', async () => {
    render(<Console threadKey="TH-1" />);
    await open();
    gateway.send(status({ windows: ['agent', 'shell', 'shell-2'], tabs: true }));
    fireEvent.click(await screen.findByRole('tab', { name: 'Shell' }));
    await waitFor(() => {
      expect(gateway.received).toContain('{"t":"window","name":"shell"}');
    });
    expect(screen.getByRole('tab', { name: 'Shell' })).toHaveAttribute('aria-selected', 'true');
    gateway.send({ t: 'selected', window: 'shell-2' });
    await waitFor(() => {
      expect(screen.getByRole('tab', { name: 'Shell 2' })).toHaveAttribute('aria-selected', 'true');
    });
    expect(screen.getByRole('tab', { name: 'Shell' })).toHaveAttribute('aria-selected', 'false');
    // A tab that closed under this viewer: the machine says where it went.
    gateway.send(status({ windows: ['agent', 'shell'], tabs: true }));
    gateway.send({ t: 'selected', window: 'agent' });
    await waitFor(() => {
      expect(screen.getByRole('tab', { name: 'Agent' })).toHaveAttribute('aria-selected', 'true');
    });
  });

  it('keeps the tab the machine named when an older window list arrives after it', async () => {
    render(<Console threadKey="TH-1" />);
    await open();
    gateway.send(status({ windows: ['agent'], tabs: true }));
    await screen.findByRole('tab', { name: 'Agent' });
    // "+" answered: the new tab is named before a window list that has it.
    gateway.send({ t: 'selected', window: 'shell' });
    gateway.send(status({ windows: ['agent'], tabs: true }));
    gateway.send(status({ windows: ['agent', 'shell'], tabs: true }));
    await waitFor(() => {
      expect(screen.getByRole('tab', { name: 'Shell' })).toHaveAttribute('aria-selected', 'true');
    });
    expect(screen.getByRole('tab', { name: 'Agent' })).toHaveAttribute('aria-selected', 'false');
  });

  it('falls back to the agent tab on a machine without tabs when the shown window goes', async () => {
    render(<Console threadKey="TH-1" />);
    await open();
    gateway.send(status({ windows: ['agent', 'shell', 'setup'] }));
    fireEvent.click(await screen.findByRole('tab', { name: 'Shell' }));
    expect(screen.getByRole('tab', { name: 'Shell' })).toHaveAttribute('aria-selected', 'true');
    gateway.send(status({ windows: ['agent', 'setup'] }));
    await waitFor(() => {
      expect(screen.getByRole('tab', { name: 'Agent' })).toHaveAttribute('aria-selected', 'true');
    });
  });

  it('moves with the arrow keys, selects with Enter and closes with Delete', async () => {
    render(<Console threadKey="TH-1" agentLabel="Codex" />);
    await open();
    gateway.send(status({ windows: ['agent', 'shell', 'setup'], tabs: true }));
    const agent = await screen.findByRole('tab', { name: 'Codex' });
    const shell = screen.getByRole('tab', { name: 'Shell' });
    const setup = screen.getByRole('tab', { name: 'Setup' });
    expect([agent.tabIndex, shell.tabIndex, setup.tabIndex]).toEqual([0, -1, -1]);
    act(() => {
      agent.focus();
    });
    fireEvent.keyDown(agent, { key: 'ArrowRight' });
    expect(shell).toHaveFocus();
    fireEvent.keyDown(shell, { key: 'ArrowRight' });
    expect(setup).toHaveFocus();
    fireEvent.keyDown(setup, { key: 'ArrowRight' });
    expect(agent).toHaveFocus();
    fireEvent.keyDown(agent, { key: 'ArrowLeft' });
    expect(setup).toHaveFocus();
    fireEvent.keyDown(agent, { key: 'Delete' });
    fireEvent.keyDown(setup, { key: 'Delete' });
    expect(shell).toHaveAttribute('aria-keyshortcuts', 'Delete');
    expect(agent).not.toHaveAttribute('aria-keyshortcuts');
    // A button activates on Enter: here, a click.
    fireEvent.click(shell);
    await waitFor(() => {
      expect(gateway.received).toEqual(
        expect.arrayContaining([
          '{"t":"window_close","name":"setup"}',
          '{"t":"window","name":"shell"}',
        ]),
      );
    });
    expect(gateway.received).not.toContain('{"t":"window_close","name":"agent"}');
  });

  it('shows one avatar a person, the typing one when they have two, and whose size it is', async () => {
    render(<Console threadKey="TH-1" />);
    await open();
    gateway.send(
      status({
        viewers: [
          { user: '@maya', mode: 'read-only' },
          { user: '@mo', mode: 'read-only' },
          { user: '@mo', mode: 'interactive' },
        ],
        sizedBy: '@mo',
      }),
    );
    const watching = await screen.findByRole('group', { name: 'Watching' });
    await waitFor(() => {
      expect(
        within(watching)
          .getAllByRole('img')
          .map((av) => av.getAttribute('title')),
      ).toEqual(['@maya: read-only', '@mo: can type; the terminal has their window size']);
    });
  });

  it('draws each viewer with the renderViewer the host gives', async () => {
    render(
      <Console
        threadKey="TH-1"
        renderViewer={(viewer) => (
          <span data-testid="viewer">{`${viewer.user} ${String(viewer.canType)} ${String(viewer.sizer)}`}</span>
        )}
      />,
    );
    await open();
    gateway.send(status({ sizedBy: '@mo' }));
    expect(await screen.findByTestId('viewer')).toHaveTextContent('@mo true true');
  });
});
