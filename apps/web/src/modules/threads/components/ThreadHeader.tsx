import {
  AgentMark,
  Button,
  Icon,
  Popover,
  PopoverContent,
  PopoverTrigger,
  SegmentedControl,
} from '@wrapt/ui';
import { Link } from '@tanstack/react-router';
import { connectCommand } from '@wrapt/media/console';
import type { RunnerState } from '@wrapt/api-client/platform';
import { ChevronLeft, Info, MessageSquare, Plug, Server, SquareTerminal } from 'lucide-react';
import { useCurrentUser, usePhoneLayout, useShortcut } from '@/shell/sdk';
import { agentName } from '../format';
import { runnerStateText, runnerStateTone, type RunnerStateFacts } from '../runner-state';
import { useInfoPanel } from '../hooks/use-info-panel';
import type { Thread } from '../types';
import { ChangesChip } from './ChangesChip';
import { BranchChip, copyWithToast } from './HeaderChips';
import { PrChip } from './PrChip';
import { runnerLimits } from './runner-limits';
import { StatusPill } from './StatusPill';
import { ThreadMenu } from './ThreadMenu';

export type ThreadMode = 'chat' | 'console';

/** The agents with a console on every machine, for a server that does not say it (before OS5c-2). */
const CONSOLE_AGENTS: ReadonlySet<Thread['agent']> = new Set(['claude', 'codex']);

/**
 * Whether the thread has a console: its agent has one on its machine (`agent_console`; OpenCode only
 * where the runner's software opens it, OS5c-2), and its runner does not say `console: none`
 * (ADR-0117 section 3; absent means a console). Without one the thread is chat only.
 */
export const hasConsole = (thread: Pick<Thread, 'runner' | 'agent'>): boolean =>
  (thread.runner?.agent_console ?? CONSOLE_AGENTS.has(thread.agent)) &&
  thread.runner?.console !== 'none';

/** *Connect* is for the thread's owner, on a live machine that has a console (mockup `connectCmd`). */
function canConnect(thread: Thread, viewerId: string): boolean {
  return (
    thread.owner_id === viewerId &&
    (thread.status === 'running' || thread.status === 'idle') &&
    hasConsole(thread) &&
    // A host runner is the owner's own computer: SSH would reach its own sshd; the console is inside Wrapt only.
    thread.runner?.kind !== 'host'
  );
}

const RUNNER_KIND: Record<string, string> = { docker: 'Docker', k8s: 'Kubernetes', host: 'Host' };

/** What the chip shows: the name, and what the thread's detail or its queue line knows of it. */
interface ChipRunner {
  name: string;
  /** `null` for a queued thread without a sandbox: the queue line names no kind. */
  kind: string | null;
  /** `null` when the runner announced nothing yet (no limits to list). */
  limits: ReturnType<typeof runnerLimits> | null;
  /** `null` when the server sent no state (an older server): no dot, no state line. */
  facts: RunnerStateFacts | null;
}

/** The chip's runner: the sandbox's, else (a queued thread) the runner it waits for (OV4e, D6). */
function chipRunner(thread: Thread): ChipRunner | null {
  const pinned = thread.runner;
  if (pinned) {
    return {
      name: pinned.name,
      kind: pinned.kind,
      limits: runnerLimits(pinned),
      facts: pinned.state
        ? {
            state: pinned.state,
            running: pinned.running,
            max_running: pinned.max_running,
            last_seen: pinned.last_seen,
            starting_until: pinned.starting_until,
          }
        : null,
    };
  }
  const waiting = thread.status === 'queued' ? thread.queue_runner : null;
  if (!waiting) return null;
  return {
    name: waiting.name,
    kind: null,
    limits: null,
    facts: waiting.state
      ? {
          state: waiting.state,
          running: waiting.running,
          max_running: waiting.max_running,
          last_seen: waiting.last_seen,
          starting_until: waiting.starting_until,
        }
      : null,
  };
}

/** The state dot (mockup `.rn-sd`): green online, warning for full and draining, hollow otherwise. */
function RunnerDot({ state }: { state: RunnerState }) {
  const ring = 'bg-transparent shadow-[inset_0_0_0_1.5px_var(--fg-3)]';
  const look =
    state === 'online' ? 'bg-good' : state === 'full' || state === 'draining' ? 'bg-warn' : ring;
  return (
    <span
      aria-hidden="true"
      data-slot="runner-dot"
      data-state={state}
      className={`size-1.75 flex-none rounded-full ${look}`}
    />
  );
}

/**
 * The runner chip (mockup `.rn-chip`): state dot, name and number of limits; the popover says the
 * state and lists the limits. On a host runner its tooltip is the sentence that it runs as the
 * server's user (mockup `runnerNote`): there is no row for it under the header (OS5c-3 D2,
 * ADR-0117 rule 2 as amended 2026-12-21).
 */
function RunnerChip({ runner }: { runner: ChipRunner }) {
  const tone = runner.limits?.tone ?? 'neutral';
  const limits = runner.limits?.limits ?? [];
  const facts = runner.facts;
  return (
    <Popover>
      <PopoverTrigger
        title={runner.limits?.note ?? 'Runner and its limits'}
        className={`inline-flex h-5 cursor-pointer items-center gap-1.25 rounded-sm bg-sunken px-2 text-xs font-medium whitespace-nowrap shadow-[inset_0_0_0_1px_var(--line)] outline-offset-2 hover:bg-hover hover:text-fg focus-visible:bg-hover focus-visible:text-fg focus-visible:outline-2 focus-visible:outline-accent data-popup-open:bg-hover data-popup-open:text-fg ${tone === 'warn' ? 'text-warn-ink' : 'text-fg-2'}`}
      >
        <Icon icon={Server} size={12} className={tone === 'warn' ? 'text-warn' : ''} />
        {facts ? <RunnerDot state={facts.state} /> : null}
        <span className="font-mono">{runner.name}</span>
        {limits.length > 0 && (
          <span className="inline-flex h-3.5 min-w-3.5 items-center justify-center rounded-full bg-sunken px-1 text-[10.5px] leading-none shadow-[inset_0_0_0_1px_var(--line-2)]">
            {limits.length}
          </span>
        )}
      </PopoverTrigger>
      <PopoverContent aria-label="Runner limits" className="min-w-60 gap-2 text-md">
        <div className="flex items-baseline gap-2">
          <b className="font-mono">{runner.name}</b>
          {runner.kind !== null ? (
            <span className="text-fg-3">{RUNNER_KIND[runner.kind] ?? runner.kind}</span>
          ) : null}
        </div>
        {facts ? (
          <div
            data-slot="runner-state"
            className={`flex items-center gap-1.75 text-base ${runnerStateTone(facts.state).warn ? 'text-warn-ink' : 'text-fg'}`}
          >
            <RunnerDot state={facts.state} />
            {runnerStateText(facts)}
          </div>
        ) : null}
        {runner.limits === null ? null : limits.length > 0 ? (
          <ul className="m-0 flex list-none flex-col gap-1.25 p-0">
            {limits.map((text) => (
              <li key={text} className="flex items-center gap-1.75 text-fg">
                <Icon icon={Info} size={13} className="flex-none text-warn-ink" />
                {text}
              </li>
            ))}
          </ul>
        ) : (
          <div className="text-fg-3">No limits apply to this runner.</div>
        )}
      </PopoverContent>
    </Popover>
  );
}

const MODES = [
  { value: 'chat', label: 'Chat', icon: <Icon icon={MessageSquare} size={14} /> },
  { value: 'console', label: 'Console', icon: <Icon icon={SquareTerminal} size={14} /> },
] as const;

/**
 * The conversation header (mockup `.convo-h`): agent mark, title, status pill, then Chat | Console,
 * and the ⋯ menu, whose first item opens the Info panel. ⌘⇧C switches Chat and Console as a
 * click does (for the owner that moves the agent: `useThreadMode`, OS5c-3 D1); ⌘⇧K shows or
 * hides the Info panel at every width.
 */
export function ThreadHeader({
  thread,
  mode,
  onModeChange,
}: {
  thread: Thread;
  mode: ThreadMode;
  onModeChange: (mode: ThreadMode) => void;
}) {
  const info = useInfoPanel();
  const viewer = useCurrentUser();
  const consoleOn = hasConsole(thread);
  const phone = usePhoneLayout();
  useShortcut({
    id: 'threads.mode',
    keys: 'mod+shift+c',
    scope: 'list:threads',
    group: 'Threads',
    label: 'Switch between chat and console',
    run: (event) => {
      event.preventDefault();
      if (!consoleOn) return;
      onModeChange(mode === 'chat' ? 'console' : 'chat');
    },
  });
  useShortcut({
    id: 'threads.context',
    keys: 'mod+shift+k',
    scope: 'list:threads',
    group: 'Threads',
    label: 'Show or hide the thread info',
    run: (event) => {
      event.preventDefault();
      info.toggle();
    },
  });
  const chip = chipRunner(thread);
  return (
    <header
      className={
        // Phone (mockup `styles.css` phone block, `.convo-h`): one row, the title truncates, and
        // the pill and the chips are hidden.
        phone
          ? 'flex flex-nowrap items-center gap-2 border-b border-line px-3 py-1.5'
          : 'flex flex-wrap items-center gap-2.5 border-b border-line px-4.5 py-2.5 min-[1240px]:flex-nowrap'
      }
    >
      {phone && (
        <Link
          to="/threads"
          // The list filter travels with the list (ADR-0026), as the rows keep it.
          search={(previous) => ({ owner: previous.owner, agent: previous.agent })}
          aria-label="Back to threads"
          className="-ml-2 inline-grid size-11 shrink-0 place-items-center rounded-md text-fg-2 outline-offset-2 active:bg-hover focus-visible:outline-2 focus-visible:outline-accent"
        >
          <Icon icon={ChevronLeft} size={20} />
        </Link>
      )}
      <AgentMark agent={thread.agent} label={agentName(thread.agent)} size="sm" />
      <h2
        className={
          phone
            ? 'min-w-0 flex-1 truncate text-[13.5px] tracking-[-0.013em]'
            : 'min-w-22.5 flex-[0_1_auto] truncate text-lg tracking-[-0.013em]'
        }
      >
        {thread.title}
      </h2>
      {phone ? null : (
        <>
          <span className="flex-none">
            <StatusPill thread={thread} />
          </span>
          {chip && <RunnerChip runner={chip} />}
          <BranchChip thread={thread} />
          <PrChip pullRequests={thread.pull_requests} repos={thread.repos} />
          <ChangesChip threadKey={thread.key} git={thread.git} />
          <span className="flex-1" />
        </>
      )}
      <span className="inline-flex flex-none items-center gap-2.5">
        {!phone && mode === 'console' && canConnect(thread, viewer.id) && (
          <Button
            size="sm"
            title="Copy the command that opens this console in your own terminal"
            onClick={() => {
              const command = connectCommand(thread.key);
              void copyWithToast(
                command,
                'Connect command copied. Paste it in your terminal.',
                `Copy this command: ${command}`,
              );
            }}
          >
            <Icon icon={Plug} size={14} />
            Connect
          </Button>
        )}
        {!phone && consoleOn && (
          <SegmentedControl
            label="View"
            options={MODES}
            value={mode}
            onValueChange={onModeChange}
          />
        )}
        <ThreadMenu thread={thread} />
      </span>
    </header>
  );
}
