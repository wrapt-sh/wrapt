import { Icon, Pill, Popover, PopoverContent, PopoverTrigger, cn } from '@wrapt/ui';
import { Check, ChevronDown, Info, Laptop, Server } from 'lucide-react';
import { useQuery } from '@tanstack/react-query';
import { useId, useState, type ReactNode } from 'react';
import { useCurrentUser } from '@/shell/sdk';
import { localRunnerQuery } from '../api';
import { RunnerStatePill } from '../components/runner-parts';
import { runnerSelectable, runnerWaitText } from '../runner-state';
import type { ImageChannel } from '../types';
import { localRunnerReasons } from './local-runner-copy';
import {
  START_FROM_CAPABILITY,
  draftRunner,
  needsRunner,
  preselected,
  type DraftProps,
} from './draft';
import {
  Faint,
  META_CHIP,
  OPT,
  POP,
  PopHead,
  PopNote,
  PopRow,
  PopSep,
  WIDTH,
  WithError,
} from './popover-parts';

/** "4 vCPU · 16 GB" from the server's label (`4 vCPU - 16 GB`): the short and the detail part. */
function sizeParts(label: string): { short: string; detail: string } {
  const [short = label, ...rest] = label.replace(/\s-\s/g, ' · ').split(' · ');
  return { short, detail: rest.join(' · ') };
}

const SEGMENT =
  'flex flex-wrap items-baseline gap-x-1.5 gap-y-1 rounded-sm px-2.25 py-1.5 text-left text-sm shadow-[inset_0_0_0_1px_var(--color-line)] outline-none hover:bg-hover focus-visible:bg-hover disabled:cursor-default disabled:opacity-45 disabled:hover:bg-transparent aria-pressed:shadow-[inset_0_0_0_1.5px_var(--color-fg)]';

const CHANNEL_LABEL: Record<ImageChannel, string> = { stable: 'Stable', canary: 'Canary' };
/** The channel a thread gets when the request names none. */
const DEFAULT_CHANNEL: ImageChannel = 'stable';

/**
 * The machine chip of the row under the box (mockup `machineChip`, `machinePop`): where the thread
 * runs. *Worktree* is the managed local runner; every other runner is a remote machine with a
 * size, an image channel and a keep-awake time. `open` and `onOpenChange` let the pane open it
 * when a send waits for a runner.
 */
export function MachineChip({
  draft,
  change,
  options,
  project,
  error,
  side,
  popupClassName,
  open: openProp,
  onOpenChange,
  compact = false,
  nameOnly = false,
}: DraftProps & {
  open?: boolean;
  onOpenChange?: (open: boolean) => void;
  /**
   * Home's box (plan E16, mockup `machinePop('home')`): the runner and the size only. No image
   * channel or keep-awake, and "This computer" only when the local runner is offered.
   */
  compact?: boolean;
  /** A narrow box: the chip names the machine only. Its menu still picks the size. */
  nameOnly?: boolean;
}): ReactNode {
  const [openState, setOpenState] = useState(false);
  const open = openProp ?? openState;
  const setOpen = onOpenChange ?? setOpenState;
  const ids = useId();
  const runners = options.runners ?? [];
  const remote = runners.filter((r) => r.local !== true);
  const localRunner = runners.find((r) => r.local === true);
  // Why "This computer" is not offered: only an administrator may read it (the local runner's status).
  const viewer = useCurrentUser();
  const why = useQuery({
    ...localRunnerQuery(),
    enabled: !compact && localRunner === undefined && viewer.role === 'admin',
    retry: false,
  }).data;
  const reasons = why && !why.available ? localRunnerReasons(why.reasons) : [];
  const preselect = preselected(options, project);
  const defaultName = (project?.default_runner ?? options.default_runner ?? null)?.name ?? null;
  const showRunner = runners.length > 0 || defaultName !== null;
  const chosen = draftRunner(draft, options, project);
  const local = chosen?.local === true;
  const size =
    options.sizes.find((s) => s.size === draft.size) ??
    options.sizes.find((s) => s.default) ??
    options.sizes[0];
  const short = size ? sizeParts(size.label).short : '';
  const waitLine = chosen ? runnerWaitText(chosen) : null;
  const channel = draft.imageChannel ?? DEFAULT_CHANNEL;
  const pickRunner = (name: string, capabilities: readonly string[] | undefined): void => {
    // A runner whose machines cannot start from a branch drops a branch picked for another one.
    change({
      runner: name,
      ...((capabilities ?? []).includes(START_FROM_CAPABILITY) ? {} : { baseBranch: undefined }),
    });
  };
  const warn = needsRunner(draft, options, project);
  return (
    <WithError error={error}>
      <Popover open={open} onOpenChange={setOpen}>
        <PopoverTrigger className={META_CHIP} title="Where the thread runs">
          <Icon icon={local ? Laptop : Server} size={15} />
          {local ? (
            <b>Worktree</b>
          ) : warn ? (
            <b className="text-warn-ink!">Pick a runner</b>
          ) : (
            <>
              <b className="truncate">{chosen?.name ?? 'Machine'}</b>
              {nameOnly ? null : <span className="text-fg-3">{short}</span>}
            </>
          )}
          <Icon icon={ChevronDown} size={13} className="text-fg-3" />
        </PopoverTrigger>
        <PopoverContent
          side={side ?? 'top'}
          align="start"
          aria-label="Where the thread runs"
          className={cn(WIDTH.machine, POP, popupClassName)}
        >
          {showRunner ? (
            <>
              <PopHead>Remote machine</PopHead>
              {remote.map((r) => {
                const selectable = runnerSelectable(r.state);
                const selected = chosen?.name === r.name;
                return (
                  <button
                    key={r.name}
                    type="button"
                    disabled={!selectable}
                    aria-pressed={selected}
                    className={OPT}
                    onClick={() => {
                      pickRunner(r.name, r.guest_capabilities);
                    }}
                  >
                    <Icon icon={Server} size={14} className="text-fg-2" />
                    <span className="min-w-0 flex-1 truncate font-mono">{r.name}</span>
                    {r.name === defaultName ? <Pill variant="accent">Default</Pill> : null}
                    <RunnerStatePill runner={r} />
                    <span className="grid size-3.5 flex-none">
                      {selected ? <Icon icon={Check} size={14} /> : null}
                    </span>
                  </button>
                );
              })}
              {draft.runner === undefined && preselect.name === null && preselect.note !== null ? (
                <PopNote>
                  <Icon icon={Info} size={13} className="mt-0.5 flex-none" />
                  <span role="alert">{preselect.note}</span>
                </PopNote>
              ) : null}
              {waitLine !== null && !local ? (
                <PopNote>
                  <Icon icon={Info} size={13} className="mt-0.5 flex-none" />
                  <span>{waitLine}</span>
                </PopNote>
              ) : null}
            </>
          ) : null}
          <PopHead id={`${ids}-size`}>Size</PopHead>
          <div
            role="group"
            aria-labelledby={`${ids}-size`}
            className="grid grid-cols-2 gap-1 px-1 pb-1.5"
          >
            {options.sizes.map((s) => {
              const parts = sizeParts(s.label);
              const on = size?.size === s.size;
              return (
                <button
                  key={s.size}
                  type="button"
                  disabled={local || s.disabled_reason != null}
                  title={s.disabled_reason ?? undefined}
                  aria-pressed={on && !local}
                  className={SEGMENT}
                  onClick={() => {
                    change({ size: s.size });
                  }}
                >
                  <b className="font-medium">{parts.short}</b>
                  {parts.detail ? <Faint>{parts.detail}</Faint> : null}
                  {s.default ? <Faint>Default</Faint> : null}
                </button>
              );
            })}
          </div>
          {compact ? null : (
            <>
              <PopHead id={`${ids}-channel`}>Image channel</PopHead>
              <div
                role="group"
                aria-labelledby={`${ids}-channel`}
                className="grid grid-cols-2 gap-1 px-1 pb-1.5"
              >
                {options.image_channels.map((c) => (
                  <button
                    key={c}
                    type="button"
                    disabled={local}
                    aria-pressed={channel === c && !local}
                    className={SEGMENT}
                    onClick={() => {
                      change({ imageChannel: c });
                    }}
                  >
                    <b className="font-medium">{CHANNEL_LABEL[c]}</b>
                    {c === DEFAULT_CHANNEL ? <Faint>Default</Faint> : null}
                  </button>
                ))}
              </div>
              <PopHead id={`${ids}-awake`}>Keep awake</PopHead>
              <label className="flex items-center gap-2 px-2.25 pb-1.5 text-sm text-fg-2">
                <input
                  type="number"
                  min={1}
                  max={8}
                  aria-labelledby={`${ids}-awake`}
                  placeholder="Off"
                  disabled={local}
                  value={draft.keepAwakeHours ?? ''}
                  className="h-7 w-20 rounded-sm border border-line-control bg-surface px-2 text-md text-fg outline-none focus-visible:border-accent disabled:opacity-45"
                  onChange={(event) => {
                    const hours =
                      event.target.value.trim() === '' ? NaN : Number(event.target.value);
                    change({ keepAwakeHours: Number.isNaN(hours) ? undefined : hours });
                  }}
                />
                hours
              </label>
            </>
          )}
          {compact && !localRunner ? null : (
            <>
              <PopSep />
              <PopHead>This computer</PopHead>
              {localRunner ? (
                <button
                  type="button"
                  disabled={!runnerSelectable(localRunner.state)}
                  aria-pressed={local}
                  className={cn(OPT, 'items-start')}
                  onClick={() => {
                    pickRunner(localRunner.name, localRunner.guest_capabilities);
                  }}
                >
                  <Icon icon={Laptop} size={14} className="mt-0.5 text-fg-2" />
                  <span className="flex min-w-0 flex-1 flex-col gap-px">
                    <span>Worktree</span>
                    <span className="text-sm text-fg-3">A new git worktree for this thread</span>
                  </span>
                  {local ? <Icon icon={Check} size={14} /> : null}
                </button>
              ) : (
                <PopRow className="text-fg-3">
                  <Icon icon={Laptop} size={14} className="flex-none" />
                  <span className="min-w-0 flex-1">
                    {reasons.length > 0 ? (
                      <>
                        Threads cannot run in a worktree on this computer yet:
                        <ul className="m-0 list-disc pl-4">
                          {reasons.map((reason) => (
                            <li key={reason}>{reason}</li>
                          ))}
                        </ul>
                      </>
                    ) : (
                      'On a local instance, threads can also run in a worktree on this computer.'
                    )}
                  </span>
                </PopRow>
              )}
            </>
          )}
        </PopoverContent>
      </Popover>
    </WithError>
  );
}
