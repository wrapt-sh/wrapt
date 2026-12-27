import { AgentMark, Icon, Switch, cn } from '@wrapt/ui';
import { useRouter } from '@tanstack/react-router';
import { Check, Zap } from 'lucide-react';
import { useState, type ReactNode } from 'react';
import {
  AUTO_EXCLUDES_FAST,
  EFFORT_LABEL,
  NO_LONGER_LISTED,
  agentUnavailable,
  catalogOf,
  effectiveEffort,
  isLocalModel,
  type Place,
} from '../model-controls';
import type { AgentUnavailable, Effort, ModelOption, ThreadAgent, ThreadOptions } from '../types';
import { Faint, OPT, PopFoot, PopHead, PopNote, PopSearch } from './popover-parts';
import type { OpencodeCheck } from './use-opencode-check';

export const MARK = 'size-3.75';

/**
 * The chip's face (mockup `chipBtn('model:…')`): mark, model, faint effort, bolt when fast. `note`
 * replaces the effort (a started thread's model its agent no longer lists).
 */
export function ModelFace({
  agent,
  agentLabel,
  label,
  effort,
  fast,
  note,
}: {
  agent: ThreadAgent;
  agentLabel: string;
  label: string;
  effort: Effort | undefined;
  fast: boolean;
  note?: string | undefined;
}): ReactNode {
  return (
    <>
      <AgentMark agent={agent} label={agentLabel} size="sm" className={MARK} />
      <span>{label}</span>
      {note ? (
        <span className="text-fg-3">· {note}</span>
      ) : effort ? (
        <span className="text-fg-3">{EFFORT_LABEL[effort]}</span>
      ) : null}
      {fast ? (
        <span title="Fast mode" className="inline-grid text-warn-ink">
          <Icon icon={Zap} size={13} />
        </span>
      ) : null}
    </>
  );
}

/** The chip's face when the draft's agent cannot be used where it runs (OS5b-1 D7). */
export const SELECT_MODEL = 'Select model';

export interface ModelSelection {
  agent: ThreadAgent;
  model: string;
  /** The chosen effort; `undefined` is the model's default. */
  effort: Effort | undefined;
  fast: boolean;
}

/** The vendor of an OpenCode model id (`anthropic/claude-opus-5-5` is `anthropic`). */
const vendorOf = (model: string): string => model.split('/')[0] ?? model;
const VENDOR_NAMES: Readonly<Partial<Record<string, string>>> = {
  anthropic: 'Anthropic',
  openai: 'OpenAI',
};

/** Where the model runs, as its row says it: the vendor, or this computer (OS5d-1). */
const whereOf = (agent: ThreadAgent, model: string): string =>
  isLocalModel(agent, model)
    ? 'On this computer'
    : (VENDOR_NAMES[vendorOf(model)] ?? vendorOf(model));

/**
 * How the check of OpenCode's models on this computer stands (OS5d-1 D2): nothing once it answered.
 * A missing CLI has its own words above.
 */
function CheckLine({ check, missing }: { check: OpencodeCheck; missing: boolean }) {
  if (check.state === 'running')
    return (
      <div role="status" className="px-2.25 py-1.5 text-sm text-fg-3">
        Checking what OpenCode has…
      </div>
    );
  if (check.state === 'done' || missing) return null;
  return (
    <PopNote>
      <span role="status" className="flex-1">
        Could not check OpenCode. This is its last list.
      </span>
      <button
        type="button"
        className="font-medium text-fg underline decoration-fg-3 underline-offset-3 outline-none hover:decoration-current focus-visible:decoration-current"
        onClick={check.again}
      >
        Try again
      </button>
    </PopNote>
  );
}

/**
 * A link to an app page outside this module (an Admin section): a single-page navigation when the
 * router is there, as `FailureText` does; a plain link otherwise.
 */
function PageLink({ href, children }: { href: string; children: ReactNode }) {
  const found = useRouter({ warn: false });
  // A component test renders the picker without a router: the link is then a plain one.
  const router = found as typeof found | undefined;
  return (
    <a
      href={href}
      onClick={(event) => {
        if (!router || event.metaKey || event.ctrlKey || event.shiftKey || event.button !== 0)
          return;
        event.preventDefault();
        router.history.push(href);
      }}
      className="text-md text-fg-2 underline decoration-fg-3 underline-offset-3 outline-none hover:text-fg hover:decoration-current focus-visible:text-fg"
    >
      {children}
    </a>
  );
}

/**
 * The tab of an agent the person cannot use where the thread runs (OS5b-1 D7, the reference's
 * "Could not load models for …"): the sentence, the reason as a link to where an administrator
 * fixes it (text for everyone else), and what to do in faint text.
 */
function Unavailable({ label, why }: { label: string; why: AgentUnavailable }) {
  return (
    <div className="flex flex-col items-start gap-1.75 px-2.25 pt-1 pb-2 text-md leading-[1.45] text-fg">
      <span>Could not load models for {label}.</span>
      {why.href ? (
        <PageLink href={why.href}>{why.reason}</PageLink>
      ) : (
        <span className="text-md text-fg-2">{why.reason}</span>
      )}
      <span className="-mt-1 text-sm text-fg-3">{why.detail}</span>
    </div>
  );
}

/**
 * The model popover's body (mockup `modelPop`), shared by the new-thread chip and the running
 * thread's chip: agent tabs (the options' order: usable first), search, the models of the place
 * the thread runs, the model's reasoning efforts and, where the model has it, the fast switch.
 *
 * For a new thread an agent the person cannot use where it runs keeps its tab, which says why;
 * a model they cannot start is disabled with the reason. `lockedAgent` makes it a started thread's
 * body: the other agents' tabs are disabled, the viewer's own availability is ignored,
 * and a model the agent no longer lists stays shown with only "back to default" and "fast off".
 * `locked` disables every control and says why (a machine image too old for them).
 */
export function ModelPopoverBody({
  options,
  selected,
  place = 'remote',
  defaultAgent,
  lockedAgent,
  locked,
  autoOn,
  check,
  gone: chosenGone,
  foot,
  onModel,
  onEffort,
  onFast,
}: {
  options: ThreadOptions;
  selected: ModelSelection;
  /** Where the thread runs: on the host runner the agents' own listing on this computer. */
  place?: Place;
  /** The agent marked *Default*; the server's default when absent. */
  defaultAgent?: ThreadAgent;
  lockedAgent?: ThreadAgent;
  locked?: string | undefined;
  /** *Approve for me* is on: fast mode is off the table. */
  autoOn?: boolean;
  /** A new thread on this computer: how the check of OpenCode's models stands (OS5d-1 D2). */
  check?: OpencodeCheck | undefined;
  /** A new thread's chosen model that the agent no longer lists; its default is used instead. */
  gone?: string | undefined;
  foot?: string;
  onModel: (agent: ThreadAgent, model: string) => void;
  /**
   * The tab's model is `model`: its default when the tab is not the selected agent. `null` goes
   * back to the model's own default (a started thread's model that is no longer listed).
   */
  onEffort: (agent: ThreadAgent, model: string, effort: Effort | null) => void;
  onFast: (agent: ThreadAgent, model: string, on: boolean) => void;
}): ReactNode {
  const [tab, setTab] = useState<ThreadAgent>(selected.agent);
  const [q, setQ] = useState('');
  const starting = lockedAgent === undefined;
  const tabOption = options.agents.find((a) => a.agent === tab);
  const catalog = catalogOf(options, tab, place);
  const why = starting ? agentUnavailable(options, tab, place) : null;
  const onTab = tab === selected.agent;
  const tabModel = onTab ? selected.model : (catalog?.default_model ?? '');
  // A started OpenCode thread holds only its model's vendor's API key, so it keeps that vendor's
  // models (OS5c-1 D3b): `anthropic/…` stays `anthropic/…`.
  const vendor = lockedAgent === 'opencode' && tab === 'opencode' ? vendorOf(selected.model) : null;
  const wanted = q.trim().toLowerCase();
  // For a new thread the models the person can use come first, this computer's own before the rest
  // (OS5d-1): without a key, OpenCode's few local models would stand under ninety refused ones.
  const rank = (m: ModelOption): number =>
    !starting ? 0 : m.unavailable_reason != null ? 2 : isLocalModel(tab, m.id) ? 0 : 1;
  const models = (catalog?.model_options ?? [])
    .filter(
      (m) =>
        (m.label.toLowerCase().includes(wanted) || m.id.toLowerCase().includes(wanted)) &&
        (vendor === null || vendorOf(m.id) === vendor),
    )
    .sort((a, b) => rank(a) - rank(b));
  const current = catalog?.model_options.find((m) => m.id === tabModel);
  // A started thread's model its agent no longer lists keeps running (OS5b-1 D5, D7).
  const gone = !starting && onTab && catalog !== undefined && current === undefined;
  const level = onTab ? effectiveEffort(current, selected.effort) : undefined;
  const off = locked !== undefined;
  const defaultTab = defaultAgent ?? options.default_agent;
  const effortButton = (
    key: string,
    label: string,
    pressed: boolean,
    disabled: boolean,
    effort: Effort | null,
  ) => (
    <button
      key={key}
      type="button"
      aria-pressed={pressed}
      disabled={disabled}
      className={cn(
        'rounded-md px-1.75 py-1 text-[12.5px] text-fg-2 outline-none hover:bg-hover hover:text-fg focus-visible:bg-hover disabled:cursor-default disabled:opacity-50 disabled:hover:bg-transparent disabled:hover:text-fg-2',
        pressed && 'bg-selected font-medium text-fg shadow-[inset_0_0_0_1px_var(--color-line-2)]',
      )}
      onClick={() => {
        onEffort(tab, tabModel, effort);
      }}
    >
      {label}
    </button>
  );
  return (
    <>
      <div
        role="tablist"
        aria-label="Agent"
        className="-mx-1.25 -mt-1.25 mb-1.5 flex gap-1 border-b border-line px-2"
      >
        {options.agents.map((a) => {
          const on = tab === a.agent;
          const fixed = lockedAgent !== undefined && a.agent !== lockedAgent;
          return (
            <button
              key={a.agent}
              type="button"
              role="tab"
              aria-selected={on}
              aria-label={a.label}
              disabled={fixed}
              title={fixed ? 'The agent is fixed once a thread starts' : a.label}
              className={cn(
                '-mb-px inline-flex items-center gap-1.5 border-b-2 border-transparent py-2.5 pb-2.25 text-sm font-medium text-fg-2 outline-none hover:text-fg disabled:cursor-default disabled:opacity-45 disabled:hover:text-fg-2',
                on ? 'border-fg px-1.5 text-fg' : 'px-2',
              )}
              onClick={() => {
                setTab(a.agent);
              }}
            >
              <AgentMark agent={a.agent} label={a.label} size="sm" className="size-4" />
              {on ? (
                <span className="inline-flex items-baseline gap-1.5 whitespace-nowrap">
                  {a.label}
                  {a.agent === defaultTab ? (
                    <span className="text-xs font-normal text-fg-3">Default</span>
                  ) : null}
                </span>
              ) : null}
            </button>
          );
        })}
      </div>
      {why ? (
        <>
          <Unavailable label={tabOption?.label ?? tab} why={why} />
          {check && tab === 'opencode' ? (
            <CheckLine check={check} missing={why.code === 'cli_not_found'} />
          ) : null}
        </>
      ) : (
        <>
          <PopSearch label="Search models" placeholder="Search models" value={q} onChange={setQ} />
          {off ? <PopNote>{locked}</PopNote> : null}
          {chosenGone !== undefined && onTab ? (
            <PopNote>
              {chosenGone.slice(chosenGone.indexOf('/') + 1)} is no longer listed. Pick another
              model, or the default is used.
            </PopNote>
          ) : null}
          {/* Above the list: OpenCode's is long, and a line under it would not be seen. */}
          {check && tab === 'opencode' ? <CheckLine check={check} missing={false} /> : null}
          <PopHead>Model</PopHead>
          {/* Its own scroll (mockup `.thp-model .thp-list`): eight rows, and it gives way first
              when the room above the chip is short. */}
          <div
            role="listbox"
            aria-label="Model"
            className="flex max-h-66 min-h-0 flex-col gap-px overflow-y-auto overscroll-contain *:shrink-0"
          >
            {gone ? (
              <button type="button" role="option" aria-selected disabled className={OPT}>
                <span className="min-w-0 flex-1 truncate">{selected.model}</span>
                <Faint>{NO_LONGER_LISTED}</Faint>
                <span className="grid size-3.5 flex-none">
                  <Icon icon={Check} size={14} />
                </span>
              </button>
            ) : null}
            {models.map((m) => {
              const chosen = onTab && m.id === selected.model;
              // A model the viewer cannot start (OpenCode: no key of its vendor); a started thread
              // keeps what the server accepts.
              const refused = starting ? (m.unavailable_reason ?? null) : null;
              return (
                <button
                  key={m.id}
                  type="button"
                  role="option"
                  aria-selected={chosen}
                  disabled={off || refused !== null}
                  className={OPT}
                  onClick={() => {
                    onModel(tab, m.id);
                  }}
                >
                  <span className="flex min-w-0 flex-1 flex-col">
                    <span className="truncate">{m.label}</span>
                    {refused !== null ? (
                      <span className="truncate text-sm text-fg-3">{refused}</span>
                    ) : null}
                  </span>
                  {m.id === catalog?.default_model ? <Faint>Default</Faint> : null}
                  {/* An agent that runs several vendors' models names the vendor (mockup `modelPop`);
                      a refused model's reason names it already. */}
                  {m.id.includes('/') && refused === null ? (
                    <Faint>{whereOf(tab, m.id)}</Faint>
                  ) : null}
                  <span className="grid size-3.5 flex-none">
                    {chosen ? <Icon icon={Check} size={14} /> : null}
                  </span>
                </button>
              );
            })}
            {models.length === 0 && !gone ? (
              <div className="px-2.25 py-2 text-sm text-fg-3">No model matches</div>
            ) : null}
          </div>
          {gone ? (
            <>
              {/* Only back to the model's own default; its efforts are no longer known (D5). */}
              <PopHead>Reasoning</PopHead>
              <div
                role="group"
                aria-label="Reasoning"
                className="flex flex-wrap gap-0.5 px-1 pb-1.5"
              >
                {effortButton(
                  'default',
                  'Default',
                  selected.effort === undefined,
                  off || selected.effort === undefined,
                  null,
                )}
                {selected.effort
                  ? effortButton(
                      selected.effort,
                      EFFORT_LABEL[selected.effort],
                      true,
                      true,
                      selected.effort,
                    )
                  : null}
              </div>
            </>
          ) : current && current.efforts.length > 0 ? (
            <>
              <PopHead>Reasoning</PopHead>
              <div
                role="group"
                aria-label="Reasoning"
                className="flex flex-wrap gap-0.5 px-1 pb-1.5"
              >
                {current.efforts.map((e) => effortButton(e, EFFORT_LABEL[e], level === e, off, e))}
              </div>
            </>
          ) : null}
          {(gone ? selected.fast : current?.fast) ? (
            <label
              title={autoOn ? AUTO_EXCLUDES_FAST : undefined}
              className="-mx-1.25 flex items-center gap-2 border-t border-line px-3.5 py-2.25 text-md"
            >
              <Icon icon={Zap} size={14} className="text-fg-2" />
              <span className="flex-1">
                Fast mode
                {autoOn ? (
                  <>
                    {' '}
                    <Faint>· {AUTO_EXCLUDES_FAST}</Faint>
                  </>
                ) : null}
              </span>
              <Switch
                aria-label="Fast mode"
                checked={onTab && selected.fast}
                // A model no longer listed can only turn fast mode off.
                disabled={off || autoOn === true || (gone && !selected.fast)}
                onCheckedChange={(on) => {
                  onFast(tab, tabModel, on);
                }}
              />
            </label>
          ) : null}
        </>
      )}
      {foot ? (
        <PopFoot>
          {vendor === null
            ? foot
            : isLocalModel('opencode', selected.model)
              ? `${foot} OpenCode keeps this computer's models in this thread; start a new thread for another vendor.`
              : `${foot} OpenCode keeps ${VENDOR_NAMES[vendor] ?? vendor} models in this thread; start a new thread for another vendor.`}
        </PopFoot>
      ) : null}
    </>
  );
}
