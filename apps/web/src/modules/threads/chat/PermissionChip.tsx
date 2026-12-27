import { Icon, Popover, PopoverContent, PopoverTrigger } from '@wrapt/ui';
import { useQuery } from '@tanstack/react-query';
import { useState } from 'react';
import { Check, ChevronDown } from 'lucide-react';
import { useCurrentUser } from '@/shell/sdk';
import { optionsQuery } from '../api';
import { useThreadActions } from '../hooks/use-thread-actions';
import { canManage } from '../permissions';
import { FAST_EXCLUDES_AUTO, GUEST_OUTDATED } from '../model-controls';
import type { Autonomy, Thread } from '../types';

export interface Mode {
  id: Autonomy;
  label: string;
  hint: string;
}

/** The modes the server knows (mockup `TH_PERMS`, in its order). */
export const MODES: readonly Mode[] = [
  {
    id: 'autonomous',
    label: 'Full access',
    hint: 'Runs any command in its machine without asking. The machine is the sandbox.',
  },
  {
    id: 'auto',
    label: 'Approve for me',
    hint: 'A safety check approves routine actions and asks you before risky ones.',
  },
  {
    id: 'ask',
    label: 'Ask first',
    hint: 'Every command and file edit waits for your approval in the chat.',
  },
];
export const DEFAULT_MODE: Autonomy = 'autonomous';

/**
 * Whether a mode can be picked and what to say when it cannot: the agent lacks it ("· Claude Code
 * only"), fast mode is on (*Approve for me* only), or the running thread's machine image predates
 * the control (`guestOutdated`).
 */
export function modeAvailability(
  mode: Mode,
  context: {
    supports: boolean;
    supporters: string[];
    fast: boolean;
    guestOutdated?: boolean;
  },
): { ok: boolean; note: string | null; hint: string } {
  if (!context.supports)
    return { ok: false, note: `${context.supporters.join(', ')} only`, hint: mode.hint };
  if (mode.id === 'auto' && context.fast)
    return { ok: false, note: FAST_EXCLUDES_AUTO, hint: mode.hint };
  if (mode.id === 'auto' && context.guestOutdated === true)
    return { ok: false, note: null, hint: GUEST_OUTDATED };
  return { ok: true, note: null, hint: mode.hint };
}

const chipClass =
  'inline-flex h-7.5 flex-none items-center gap-1.5 rounded-md px-2 text-sm whitespace-nowrap text-fg-2';

/**
 * The permission chip of the composer (THR-FR-30): the thread's autonomy, changed through
 * `PATCH /threads/{key}`. Only the owner and administrators may change it, and not on a loop
 * run; everyone else sees the current mode without a menu.
 */
export function PermissionChip({ thread }: { thread: Thread }) {
  const viewer = useCurrentUser();
  const options = useQuery(optionsQuery());
  const { setAutonomy } = useThreadActions(thread);
  const [open, setOpen] = useState(false);
  const current = MODES.find((m) => m.id === thread.autonomy) ?? MODES[0];
  if (!current) return null;
  if (!canManage(thread, viewer) || thread.kind === 'loop_run')
    return (
      <span className={chipClass} title="Permission mode">
        {current.label}
      </span>
    );
  const agents = options.data?.agents ?? [];
  /** The agents whose autonomy list has `mode`; unknown until the options arrive. */
  const supporters = (mode: Autonomy): string[] =>
    agents.filter((a) => a.autonomy.includes(mode)).map((a) => a.label);
  const supports = (mode: Autonomy): boolean => {
    const agent = agents.find((a) => a.agent === thread.agent);
    return agent ? agent.autonomy.includes(mode) : true;
  };
  return (
    <Popover open={open} onOpenChange={setOpen}>
      <PopoverTrigger
        className={`${chipClass} hover:bg-hover data-popup-open:bg-hover max-md:[&>svg]:hidden`}
        title="Permission mode"
      >
        <span>{current.label}</span>
        <Icon icon={ChevronDown} size={13} />
      </PopoverTrigger>
      <PopoverContent
        side="top"
        align="end"
        aria-label="Permission mode"
        className="w-82.5 max-w-[calc(100vw-2rem)] gap-0.5 p-1.25"
      >
        <div className="px-2 pt-1.5 pb-1 text-sm font-medium text-fg-3">Permissions</div>
        {MODES.map((mode) => {
          const { ok, note, hint } = modeAvailability(mode, {
            supports: supports(mode.id),
            supporters: supporters(mode.id),
            fast: thread.fast === true,
            guestOutdated: thread.model_controls === false,
          });
          return (
            <button
              key={mode.id}
              type="button"
              disabled={!ok}
              className="flex items-start gap-2 rounded-sm px-2 py-1.5 text-left hover:bg-hover disabled:cursor-default disabled:opacity-50 disabled:hover:bg-transparent"
              onClick={() => {
                setOpen(false);
                if (mode.id !== thread.autonomy) setAutonomy(mode.id);
              }}
            >
              <span className="flex min-w-0 flex-1 flex-col">
                <span className="text-md">
                  {mode.label}
                  {mode.id === DEFAULT_MODE ? <span className="text-fg-3"> Default</span> : null}
                  {note === null ? null : <span className="text-fg-3"> · {note}</span>}
                </span>
                <span className="text-sm text-fg-3">{hint}</span>
              </span>
              {mode.id === thread.autonomy ? <Icon icon={Check} size={13} /> : null}
            </button>
          );
        })}
        <div className="px-2 pt-1.5 pb-1 text-sm text-fg-3">
          Effects outside the machine are always checked: review policies and protected branches.
        </div>
      </PopoverContent>
    </Popover>
  );
}
