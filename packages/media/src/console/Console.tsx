import { useEffect, useId, useRef, useState, type ReactNode } from 'react';
import {
  Button,
  Dialog,
  DialogBody,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
  Icon,
} from '@wrapt/ui';
import { Bot, Copy, Terminal as TerminalIcon } from 'lucide-react';
import { ConsoleConnection, type ConnectionState } from './ConsoleConnection';
import { ConsoleTabs } from './ConsoleTabs';
import { viewersOf, type ConsoleViewer } from './viewers';
import type { GetTicket, StatusFrame } from './frames';
import type { TerminalSession } from './terminal';
import { linkTarget, pasteNeedsConfirmation } from './security';
import '@xterm/xterm/css/xterm.css';
import './console.css';

export interface ConsoleProps {
  threadKey: string;
  /** The command the SSH bar shows and copies; without it the bar is left out. */
  connectCommand?: string;
  getTicket?: GetTicket;
  /**
   * What to say while there is no connection and the server gave no reason. The console cannot
   * tell whether the thread's machine still runs, so the text must be true either way.
   */
  lostText?: string | undefined;
  /** What the person can do about it; it follows the reason. */
  hint?: string | undefined;
  /** When this changes, a console that has stopped asks for a terminal again. */
  retryOn?: string;
  screenReaderMode?: boolean;
  /** The agent's tab: its name (*OpenCode*, *Claude Code*, *Codex*); "Agent" without one. */
  agentLabel?: string;
  /** The agent's mark on its tab; a robot without one. */
  agentIcon?: ReactNode;
  /**
   * One avatar of who watches, with its tooltip (`viewerTitle`). Without it, the handle's
   * initials, and the handle in the tooltip.
   */
  renderViewer?: (viewer: ConsoleViewer) => ReactNode;
}
type Confirmation = { kind: 'link'; url: string } | { kind: 'paste'; text: string };

/** The thread's tmux console, with the mockup's SSH bar and terminal box (ADR-0053). */
export function Console(props: ConsoleProps) {
  // A new thread always gets a new renderer, connection, window selection and confirmation state.
  return <ConsoleView key={props.threadKey} {...props} />;
}

function ConsoleView({
  threadKey,
  connectCommand: command,
  getTicket,
  lostText = 'No connection to the terminal.',
  hint,
  retryOn,
  screenReaderMode = false,
  agentLabel = 'Agent',
  agentIcon = <Icon icon={Bot} size={14} />,
  renderViewer,
}: ConsoleProps) {
  const host = useRef<HTMLDivElement>(null);
  const runtime = useRef<TerminalSession | undefined>(undefined);
  const connection = useRef<ConsoleConnection | undefined>(undefined);
  const readerMode = useRef(screenReaderMode);
  const [state, setState] = useState<ConnectionState>('connecting');
  /** Why there is no terminal, when the server said so. */
  const [reason, setReason] = useState<string>();
  const [readOnly, setReadOnly] = useState(false);
  const [status, setStatus] = useState<StatusFrame>();
  const [selectedWindow, setSelectedWindow] = useState('agent');
  const panelId = useId();
  const [hoveredUrl, setHoveredUrl] = useState<string>();
  const [confirmation, setConfirmation] = useState<Confirmation>();
  const [copyMessage, setCopyMessage] = useState('');

  useEffect(() => {
    readerMode.current = screenReaderMode;
    runtime.current?.setScreenReaderMode(screenReaderMode);
  }, [screenReaderMode]);

  useEffect(() => {
    const element = host.current;
    if (!element) return;
    let disposed = false;
    let release: (() => void) | undefined;
    // Keep the heavy terminal runtime outside the importing screen's chunk and render phase.
    void import('./terminal')
      .then(({ mountTerminal }) => {
        if (disposed) return;
        const transport = new ConsoleConnection({ threadKey, ...(getTicket ? { getTicket } : {}) });
        connection.current = transport;
        const terminal = mountTerminal(element, {
          screenReaderMode: readerMode.current,
          onInput: (data) => {
            transport.sendInput(data);
          },
          onLinkHover: setHoveredUrl,
          onLink: (value) => {
            const target = linkTarget(value, window.location.origin);
            if (!target) return;
            setHoveredUrl(target.url);
            if (target.external) setConfirmation({ kind: 'link', url: target.url });
            else window.open(target.url, '_blank', 'noopener');
          },
        });
        runtime.current = terminal;
        terminal.setScreenReaderMode(readerMode.current);
        let resizeTimer: ReturnType<typeof setTimeout> | undefined;
        const scheduleFit = () => {
          clearTimeout(resizeTimer);
          resizeTimer = setTimeout(() => {
            if (disposed) return;
            const size = terminal.fit();
            transport.resize(size.cols, size.rows);
          }, 100);
        };
        const unsubscribe = [
          transport.on('state', (next) => {
            setState(next);
            // Kept while the console tries again by itself: the cause is still the same.
            if (next === 'connecting' || next === 'open') setReason(undefined);
            terminal.setInputEnabled(transport.interactive);
            if (next === 'open') scheduleFit();
          }),
          transport.on('mode', ({ readOnly: next }) => {
            setReadOnly(next);
            terminal.setInputEnabled(transport.interactive);
            scheduleFit();
          }),
          transport.on('status', (next) => {
            setStatus(next);
            // A machine with tabs names this viewer's tab itself (`selected`), also when one
            // closes; its window lists can arrive after that word and must not undo it. An older
            // machine says nothing: a tab that closed under this viewer is the agent's.
            if (next.tabs === true) return;
            setSelectedWindow((selected) =>
              next.windows.includes(selected) || next.windows.length === 0
                ? selected
                : next.windows.includes('agent')
                  ? 'agent'
                  : (next.windows[0] ?? 'agent'),
            );
          }),
          // The tab this viewer shows is the machine's word, not only its own click.
          transport.on('selected', ({ window: name }) => {
            setSelectedWindow(name);
          }),
          transport.on('output', terminal.write),
          transport.on('error', ({ code, reason: next }) => {
            setReason((before) => next ?? (code === 'unavailable' ? before : undefined));
          }),
        ];
        const observer = new ResizeObserver(scheduleFit);
        observer.observe(element);
        scheduleFit();
        // Font loading changes cell metrics even when the containing element's size stays the same.
        void document.fonts.ready.then(() => {
          if (!disposed) scheduleFit();
        });
        const onPaste = (event: ClipboardEvent) => {
          event.preventDefault();
          event.stopImmediatePropagation();
          if (!transport.interactive) return;
          const text = event.clipboardData?.getData('text/plain');
          if (!text) return;
          if (pasteNeedsConfirmation(text)) setConfirmation({ kind: 'paste', text });
          else terminal.paste(text);
        };
        // Capture prevents xterm's textarea and right-click paste path from bypassing confirmation.
        element.addEventListener('paste', onPaste, true);
        release = () => {
          clearTimeout(resizeTimer);
          observer.disconnect();
          element.removeEventListener('paste', onPaste, true);
          unsubscribe.forEach((off) => {
            off();
          });
          transport.dispose();
          terminal.dispose();
          runtime.current = undefined;
          connection.current = undefined;
        };
        transport.connect();
      })
      .catch(() => {
        if (!disposed) setState('stopped');
      });
    return () => {
      disposed = true;
      release?.();
    };
  }, [threadKey, getTicket]);

  useEffect(() => {
    if (connection.current?.state === 'stopped') connection.current.retry();
  }, [retryOn]);

  const copy = async () => {
    if (command === undefined) return;
    try {
      await navigator.clipboard.writeText(command);
      setCopyMessage('Copied');
    } catch {
      setCopyMessage('Could not copy command');
    }
  };
  const lost = state === 'reconnecting' || state === 'stopped';
  // "+" and the x: the owner's open connection, on a machine that opens tabs (`status.tabs`).
  const interactive = (state === 'open' || state === 'catching_up') && !readOnly;
  const overlay =
    state === 'reconnecting'
      ? 'Reconnecting…'
      : state === 'catching_up'
        ? 'Catching up'
        : undefined;
  const closeConfirmation = () => {
    setConfirmation(undefined);
    runtime.current?.focus();
  };
  const confirm = () => {
    if (confirmation?.kind === 'link') window.open(confirmation.url, '_blank', 'noopener');
    else if (confirmation?.kind === 'paste' && connection.current?.interactive)
      runtime.current?.paste(confirmation.text);
    closeConfirmation();
  };

  return (
    <div className="wrapt-console">
      {command === undefined ? null : (
        <div className="wrapt-console-connect">
          <Icon icon={TerminalIcon} />
          <code>{command}</code>
          <Button
            size="sm"
            onClick={() => {
              void copy();
            }}
          >
            <Icon icon={Copy} />
            Copy
          </Button>
          <span className="wrapt-console-sr" role="status">
            {copyMessage}
          </span>
        </div>
      )}
      <ConsoleTabs
        windows={status?.windows.length ? status.windows : ['agent']}
        selected={selectedWindow}
        setup={status?.setup}
        agentLabel={agentLabel}
        agentIcon={agentIcon}
        canEdit={status?.tabs === true && interactive}
        readOnly={readOnly}
        viewers={viewersOf(status)}
        renderViewer={renderViewer}
        panelId={panelId}
        onSelect={(name) => {
          if (connection.current?.selectWindow(name)) setSelectedWindow(name);
          // The picked tab takes the keyboard, as a terminal's tabs do.
          runtime.current?.focus();
        }}
        onOpen={() => {
          connection.current?.openWindow();
          // Left on "+", a typed Space or Enter would press it again and open another tab.
          runtime.current?.focus();
        }}
        onClose={(name) => {
          connection.current?.closeWindow(name);
        }}
      />
      <div className="wrapt-console-stage">
        <div
          ref={host}
          id={panelId}
          className="wrapt-console-term"
          role="tabpanel"
          aria-label="Terminal"
          aria-busy={state === 'connecting' || state === 'reconnecting' || state === 'catching_up'}
        />
        {overlay ? (
          <div className="wrapt-console-overlay" role="status">
            {overlay}
          </div>
        ) : null}
        {hoveredUrl ? (
          <div className="wrapt-console-url" role="tooltip">
            {hoveredUrl}
          </div>
        ) : null}
      </div>
      {lost ? (
        <div className="wrapt-console-lost" role="status">
          <span>{[reason ?? lostText, hint].filter(Boolean).join(' ')}</span>
          <Button
            size="sm"
            onClick={() => {
              connection.current?.retry();
            }}
          >
            Retry
          </Button>
        </div>
      ) : null}
      <Dialog
        open={confirmation !== undefined}
        onOpenChange={(open) => {
          if (!open) closeConfirmation();
        }}
      >
        <DialogContent>
          <DialogHeader>
            <DialogTitle>
              {confirmation?.kind === 'link' ? 'Open external link?' : 'Confirm paste'}
            </DialogTitle>
            <DialogDescription>
              {confirmation?.kind === 'link'
                ? 'This link opens outside Wrapt.'
                : 'This paste contains more than five lines or control characters. It may run commands.'}
            </DialogDescription>
          </DialogHeader>
          <DialogBody>
            <pre className="wrapt-console-confirm-text">
              {confirmation?.kind === 'link' ? confirmation.url : confirmation?.text}
            </pre>
          </DialogBody>
          <DialogFooter>
            <Button onClick={closeConfirmation}>Cancel</Button>
            <Button variant="primary" onClick={confirm}>
              {confirmation?.kind === 'link' ? 'Open link' : 'Paste'}
            </Button>
          </DialogFooter>
        </DialogContent>
      </Dialog>
    </div>
  );
}
