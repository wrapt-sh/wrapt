import { Avatar, Icon } from '@wrapt/ui';
import { Cog, Plus, Terminal as TerminalIcon, X } from 'lucide-react';
import { Fragment, useRef, type KeyboardEvent, type ReactNode } from 'react';
import type { SetupState } from './frames';
import { viewerTitle, type ConsoleViewer } from './viewers';

/** threadd's shell tabs: `shell`, then `shell-2`, `shell-3`, ... At most eight (D3). */
const SHELL = /^shell(?:-(\d+))?$/;
const MAX_SHELLS = 8;
const closable = (name: string) => name === 'setup' || SHELL.test(name);

function tabTitle(name: string, agentLabel: string, setup: SetupState | undefined): string {
  if (name === 'agent') return agentLabel;
  if (name === 'setup') return setup === 'failed' ? 'Setup failed' : 'Setup';
  const shell = SHELL.exec(name);
  if (shell) return shell[1] === undefined ? 'Shell' : `Shell ${shell[1]}`;
  return name;
}

/** Without the host's people: the handle's initials, and the handle in the tooltip. */
function DefaultViewer({ viewer }: { viewer: ConsoleViewer }) {
  const title = viewerTitle(viewer.user, viewer);
  return (
    <Avatar name={viewer.user.replace(/^@/, '')} seed={viewer.user} title={title} label={title} />
  );
}

export interface ConsoleTabsProps {
  windows: readonly string[];
  selected: string;
  setup: SetupState | undefined;
  agentLabel: string;
  agentIcon: ReactNode;
  /** The owner on a machine that opens and closes tabs: "+" and the x. */
  canEdit: boolean;
  readOnly: boolean;
  viewers: readonly ConsoleViewer[];
  renderViewer: ((viewer: ConsoleViewer) => ReactNode) | undefined;
  /** The terminal's `tabpanel`. */
  panelId: string;
  onSelect: (name: string) => void;
  onOpen: () => void;
  onClose: (name: string) => void;
}

/**
 * The bar over the terminal, in the style of Rex (mockup `cnBar`, `.cn-*`): pills with an icon
 * and a title that fades out, the selected one lighter; "+" after the last; "Read-only" and who
 * watches at the right end. The pills are a `tablist`: the arrow keys move, Enter selects and
 * Delete closes a shell or the setup tab. The x is a pointer target beside the tab, hidden from
 * the accessibility tree, since a `tablist` may own only tabs; "+" sits after the list for the
 * same reason.
 */
export function ConsoleTabs({
  windows,
  selected,
  setup,
  agentLabel,
  agentIcon,
  canEdit,
  readOnly,
  viewers,
  renderViewer,
  panelId,
  onSelect,
  onOpen,
  onClose,
}: ConsoleTabsProps) {
  const tabs = useRef(new Map<string, HTMLButtonElement>());
  const focusAt = (index: number) => {
    const name = windows[(index + windows.length) % windows.length];
    if (name !== undefined) tabs.current.get(name)?.focus();
  };
  const onKeyDown = (event: KeyboardEvent<HTMLButtonElement>, name: string) => {
    const index = windows.indexOf(name);
    switch (event.key) {
      case 'ArrowRight':
        focusAt(index + 1);
        break;
      case 'ArrowLeft':
        focusAt(index - 1);
        break;
      case 'Home':
        focusAt(0);
        break;
      case 'End':
        focusAt(windows.length - 1);
        break;
      case 'Delete':
        if (!canEdit || !closable(name)) return;
        onClose(name);
        focusAt(index - 1);
        break;
      default:
        return;
    }
    event.preventDefault();
  };
  const shells = windows.filter((name) => SHELL.test(name)).length;
  const full = shells >= MAX_SHELLS;
  return (
    <div className="wrapt-console-bar">
      <div className="wrapt-console-tabs">
        <div role="tablist" aria-label="Console tabs" className="wrapt-console-tablist">
          {windows.map((name) => {
            const title = tabTitle(name, agentLabel, setup);
            const on = name === selected;
            const close = canEdit && closable(name);
            const icon =
              name === 'agent' ? (
                agentIcon
              ) : name === 'setup' ? (
                <Icon icon={Cog} size={14} />
              ) : (
                <Icon icon={TerminalIcon} size={14} />
              );
            return (
              <div
                key={name}
                role="presentation"
                className="wrapt-console-tab"
                data-on={on ? '' : undefined}
                data-bad={name === 'setup' && setup === 'failed' ? '' : undefined}
              >
                <button
                  ref={(element) => {
                    if (element) tabs.current.set(name, element);
                    else tabs.current.delete(name);
                  }}
                  type="button"
                  role="tab"
                  aria-selected={on}
                  aria-controls={panelId}
                  aria-keyshortcuts={close ? 'Delete' : undefined}
                  tabIndex={on ? 0 : -1}
                  title={title}
                  onClick={() => {
                    onSelect(name);
                  }}
                  onKeyDown={(event) => {
                    onKeyDown(event, name);
                  }}
                >
                  <span className="wrapt-console-tab-icon" aria-hidden="true">
                    {icon}
                  </span>
                  <span className="wrapt-console-tab-title">{title}</span>
                </button>
                {close ? (
                  <button
                    type="button"
                    className="wrapt-console-x"
                    aria-hidden="true"
                    tabIndex={-1}
                    aria-label={`Close ${title}`}
                    title="Close"
                    onClick={() => {
                      onClose(name);
                    }}
                  >
                    <Icon icon={X} size={12} />
                  </button>
                ) : null}
              </div>
            );
          })}
        </div>
        {canEdit ? (
          <button
            type="button"
            className="wrapt-console-add"
            aria-label="New shell tab"
            aria-disabled={full ? 'true' : undefined}
            title={full ? 'Close a tab to open another' : 'New shell tab'}
            onClick={() => {
              if (!full) onOpen();
            }}
          >
            <Icon icon={Plus} size={15} />
          </button>
        ) : null}
      </div>
      <span className="wrapt-console-gap" />
      {readOnly ? (
        <span className="wrapt-console-ro" title="Only the thread’s owner can type here">
          Read-only
        </span>
      ) : null}
      {viewers.length > 0 ? (
        <span role="group" aria-label="Watching" className="wrapt-console-who">
          {viewers.map((viewer) => (
            <Fragment key={viewer.user}>
              {renderViewer ? renderViewer(viewer) : <DefaultViewer viewer={viewer} />}
            </Fragment>
          ))}
        </span>
      ) : null}
    </div>
  );
}
