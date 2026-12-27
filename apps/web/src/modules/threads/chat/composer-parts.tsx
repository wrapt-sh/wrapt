import { Icon, Popover, PopoverContent, PopoverTrigger } from '@wrapt/ui';
import { Check, ChevronRight, ClipboardList, Plug, Plus, type LucideIcon } from 'lucide-react';
import { useState, type ReactNode } from 'react';
import type { ContextUsage } from '../types';
import { PluginsPanel } from '../new-thread/PluginsPanel';
import { Faint, ICON_BUTTON, OPT, POP, WIDTH } from '../new-thread/popover-parts';

/*
 * The pieces of the composer's tool row (mockup `composerHTML`): the `+` menu (Attach files TC6,
 * Plan first TC5 and Plugins TC3) and the context ring (TC10). Each renders nothing until
 * it has something to show, so there is no dead control. Dictation (TC11) is `DictationButton`.
 */

/** One entry above the menu's separator (mockup `plusPop`). A disabled entry shows its `reason`. */
export interface PlusItem {
  id: string;
  label: string;
  icon: LucideIcon;
  disabled?: boolean;
  reason?: string | undefined;
  onSelect: () => void;
}

/** The `+` button's tooltip: its items, as the mockup's "Attach files, plan, plugins". */
const plusTitle = (items: readonly PlusItem[]): string =>
  [...items.map((item) => item.label), 'Plan', 'Plugins']
    .map((label, i) => (i === 0 ? label : label.toLowerCase()))
    .join(', ');

/**
 * The `+` button and its menu (mockup `plusPop` for a follow-up): the composer's `items` (Attach
 * files), a separator, *Plan first* (TC5; a check while on, disabled with its reason when the
 * thread or its model cannot plan) and *Plugins*, whose panel lists the tools every thread has.
 */
export function PlusMenu({
  items = [],
  plan,
  planBlock,
  onPlan,
}: {
  items?: readonly PlusItem[];
  /** *Plan first* is on for the next message. */
  plan: boolean;
  /** Why *Plan first* is not available, if it is not. */
  planBlock: string | undefined;
  onPlan: (on: boolean) => void;
}): ReactNode {
  const [open, setOpen] = useState(false);
  const [panel, setPanel] = useState<'menu' | 'plugins'>('menu');
  return (
    <Popover
      open={open}
      onOpenChange={(next) => {
        setOpen(next);
        if (next) setPanel('menu');
      }}
    >
      <PopoverTrigger
        className={ICON_BUTTON}
        aria-label="Add"
        aria-haspopup="menu"
        title={plusTitle(items)}
      >
        <Icon icon={Plus} size={18} />
      </PopoverTrigger>
      <PopoverContent
        side="top"
        align="start"
        aria-label="Add"
        className={`${panel === 'menu' ? WIDTH.menu : WIDTH.wide} ${POP}`}
      >
        {panel === 'menu' ? (
          <div role="menu" aria-label="Add" className="flex flex-col gap-px">
            {items.map((item) => (
              <button
                key={item.id}
                type="button"
                role="menuitem"
                aria-disabled={item.disabled ? true : undefined}
                title={item.disabled ? item.reason : undefined}
                className={`${OPT} ${item.disabled ? 'cursor-default opacity-50 hover:bg-transparent' : ''}`}
                onClick={() => {
                  if (item.disabled) return;
                  setOpen(false);
                  item.onSelect();
                }}
              >
                <Icon icon={item.icon} size={14} className="text-fg-2" />
                <span className="flex min-w-0 flex-1 flex-col">
                  <span>{item.label}</span>
                  {item.disabled && item.reason ? (
                    <span className="text-sm text-fg-3">{item.reason}</span>
                  ) : null}
                </span>
              </button>
            ))}
            {items.length > 0 ? (
              <div role="separator" className="-mx-1.25 my-1 h-px flex-none bg-line" />
            ) : null}
            <button
              type="button"
              role="menuitem"
              className={`${OPT} disabled:cursor-default disabled:opacity-55`}
              disabled={planBlock !== undefined}
              title={planBlock}
              onClick={() => {
                onPlan(!plan);
                setOpen(false);
              }}
            >
              <Icon icon={ClipboardList} size={14} className="text-fg-2" />
              <span className="min-w-0 flex-1">Plan first</span>
              {planBlock !== undefined ? <Faint>{planBlock}</Faint> : null}
              {planBlock === undefined && plan ? <Icon icon={Check} size={14} /> : null}
            </button>
            <button
              type="button"
              role="menuitem"
              className={OPT}
              onClick={() => {
                setPanel('plugins');
              }}
            >
              <Icon icon={Plug} size={14} className="text-fg-2" />
              <span className="min-w-0 flex-1">Plugins</span>
              <Icon icon={ChevronRight} size={13} className="text-fg-3" />
            </button>
          </div>
        ) : (
          <div role="group" aria-label="Plugins" className="flex flex-col gap-px">
            <PluginsPanel
              onBack={() => {
                setPanel('menu');
              }}
            />
          </div>
        )}
      </PopoverContent>
    </Popover>
  );
}

/** The share of the context window from which the ring turns amber (the agent will compact soon). */
const WARN_FROM = 80;

/**
 * The context ring (mockup `ctxRing`, THR-FR-174): how much of the model's context window the
 * agent has used. Hidden until the agent's first report (no usage) and for Codex (no measure).
 */
export function ContextRing({ usage }: { usage: ContextUsage | null | undefined }): ReactNode {
  if (!usage || usage.window <= 0) return null;
  const pct = Math.min(100, Math.round((usage.used / usage.window) * 100));
  const warn = pct >= WARN_FROM;
  const label = `${String(pct)}% of the context used`;
  return (
    <span
      role="img"
      aria-label={label}
      title={label}
      data-level={warn ? 'warn' : undefined}
      className="mr-0.5 grid size-[26px] cursor-default place-items-center"
    >
      <i
        className={`size-3.5 rounded-full border-[1.5px] p-0.5 ${warn ? 'border-warn' : 'border-fg-3'}`}
        style={{
          background: `conic-gradient(${warn ? 'var(--warn)' : 'var(--fg-3)'} ${String(pct)}%, transparent 0) content-box`,
        }}
      />
    </span>
  );
}

/** The mockup's `stop` icon: a filled rounded square. */
export function StopIcon() {
  return (
    <svg viewBox="0 0 24 24" width={18} height={18} aria-hidden="true" fill="currentColor">
      <rect x="5.5" y="5.5" width="13" height="13" rx="3" stroke="none" />
    </svg>
  );
}
