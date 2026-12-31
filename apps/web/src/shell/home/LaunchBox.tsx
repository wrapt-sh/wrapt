import {
  Button,
  Icon,
  Popover,
  PopoverContent,
  PopoverTrigger,
  buttonVariants,
  cn,
} from '@wrapt/ui';
import { Check, FileText, Plus, Search, X } from 'lucide-react';
import {
  Suspense,
  useCallback,
  useEffect,
  useLayoutEffect,
  useRef,
  useState,
  type ReactNode,
} from 'react';
import { AnswerCard } from '@/shell/ask/AnswerCard';
import { ASK_MODE_ID, askPlaceholder } from '@/shell/ask/mode';
import { anyOf, useThings } from '@/shell/plugins/things';
import { useAskSession } from '@/shell/ask/session';
import { iconFor } from '@/shell/frame/icons';
import { ErrorState } from '@/shell/states/States';
import {
  DictationButton,
  DictationGhost,
  useDictation,
  useRefPicker,
  type RefPick,
} from '@/shell/sdk';
import type {
  LaunchAvailability,
  LaunchModeSpec,
  LaunchPill,
  LaunchSubmit,
} from '@/shell/sdk/manifest';
import { useShellServices } from '@/shell/services';
import type { SearchItem } from '@/shell/search/types';
import { useHomeBox, type HomeBox } from './box-context';
import { HomeSection } from './HomeSection';
import { Availability, modesKey, refOwner, useLaunchModes, type ModeEntry } from './launch-modes';
import { MAX_PILLS } from './pills';

export { MAX_PILLS };
/** The id of Threads' mode, which *Continue in a thread* switches to (plan E7). */
const THREAD_MODE_ID = 'thread';
/** Hits per + Context search. */
const CONTEXT_LIMIT = 8;
/** The box grows with the text up to this height, as the threads composer does. */
const MAX_HEIGHT = 260;

/** The box's place while a mode is still deciding: its shape, quietly pulsing. */
function BoxLoading() {
  return (
    <div
      role="status"
      className="panel lp-box h-[150px] animate-pulse rounded-md border border-line bg-surface shadow-sm motion-reduce:animate-none"
    >
      <span className="sr-only">Loading the box…</span>
    </div>
  );
}

/** Tells Home whether the box shows, once its modes have decided (Home Focus plan D1, D3). */
function Shown({
  value,
  report,
}: {
  value: boolean;
  report: ((shown: boolean) => void) | undefined;
}) {
  useEffect(() => {
    report?.(value);
  }, [value, report]);
  return null;
}

/**
 * Home's box section (plan E1, E13): the shell's Ask and the modes of the modules on in the
 * project whose availability is true. While a mode is still deciding the box waits; when a mode
 * could not decide (its read failed) and no other mode is available, the section says so with Retry
 * (SHL-FR-100); with no mode available it is not shown. `onShown` hears whether the box shows:
 * without one, Home leads with Needs you (mockup `.lp.nobox`).
 */
export function LaunchSection({ onShown }: { onShown?: (shown: boolean) => void }) {
  const modes = useLaunchModes();
  const draft = useHomeBox();
  const key = modesKey(modes);
  return (
    <div data-home-box className="contents">
      {modes.length === 0 ? (
        <Shown value={false} report={onShown} />
      ) : (
        <HomeSection key={key} title="Couldn't load the box">
          <Availability modes={modes} done={[]}>
            {(probed) => {
              if (probed.some((p) => p.availability.pending === true)) return <BoxLoading />;
              const available = probed.filter((p) => p.availability.available).map((p) => p.entry);
              if (available.length > 0)
                return (
                  <>
                    <Shown value report={onShown} />
                    <LaunchBox modes={available} draft={draft} />
                  </>
                );
              const failed = probed.flatMap((p) =>
                p.availability.retry ? [p.availability.retry] : [],
              );
              return failed.length === 0 ? (
                <Shown value={false} report={onShown} />
              ) : (
                <ErrorState
                  title="Couldn't load the box"
                  onRetry={() => {
                    for (const retry of failed) retry();
                  }}
                />
              );
            }}
          </Availability>
        </HomeSection>
      )}
    </div>
  );
}

/** Calls one mode's `useAvailability` (the parent keys it by the mode, so the hook is stable). */
function ProbeOne({
  spec,
  children,
}: {
  spec: LaunchModeSpec;
  children: (availability: LaunchAvailability) => ReactNode;
}) {
  return children(spec.useAvailability());
}

/**
 * The answer card's section (plan E13, HL6): after the box, where Ask is offered. *Continue in a
 * thread* shows only where the thread mode is available (plan E7, E1 `useAvailability`). It fails
 * alone, as every section of Home does.
 */
export function AnswerSection() {
  const modes = useLaunchModes();
  const ask = modes.find((m) => m.spec.id === ASK_MODE_ID);
  const thread = modes.find((m) => m.spec.id === THREAD_MODE_ID);
  if (!ask) return null;
  return (
    <HomeSection title="Couldn't load the answer">
      <ProbeOne key={`${ask.module}.${ask.spec.id}`} spec={ask.spec}>
        {(asking) =>
          !asking.available ? null : thread ? (
            <ProbeOne key={`${thread.module}.${thread.spec.id}`} spec={thread.spec}>
              {(starting) => <AnswerCard canContinue={starting.available} />}
            </ProbeOne>
          ) : (
            <AnswerCard canContinue={false} />
          )
        }
      </ProbeOne>
    </HomeSection>
  );
}

function Pill({
  pill,
  icon,
  onRemove,
}: {
  pill: LaunchPill;
  icon: string | undefined;
  onRemove: () => void;
}) {
  return (
    <span
      data-pill
      className="nc-tag inline-flex h-6 max-w-[260px] min-w-0 items-center gap-1.25 rounded-md bg-sunken pr-1 pl-2 text-xs text-fg-2 shadow-[inset_0_0_0_1px_var(--color-line)]"
    >
      <Icon icon={iconFor(icon) ?? FileText} size={13} className="flex-none" />
      <span className="mono flex-none font-mono whitespace-nowrap">{pill.ref}</span>
      {pill.title ? <span className="min-w-0 truncate text-fg">{pill.title}</span> : null}
      <button
        type="button"
        aria-label={`Remove ${pill.ref}`}
        onClick={onRemove}
        className="grid size-4.5 flex-none place-items-center rounded-sm text-fg-3 hover:bg-hover hover:text-fg"
      >
        <Icon icon={X} size={13} />
      </button>
    </span>
  );
}

/** + Context (plan E3): a search popover; a result becomes a pill. */
function ContextPicker({
  pills,
  onPick,
}: {
  pills: readonly LaunchPill[];
  onPick: (hit: RefPick) => void;
}) {
  const { search, registry } = useShellServices();
  const things = useThings();
  const [open, setOpen] = useState(false);
  const [query, setQuery] = useState('');
  const [hits, setHits] = useState<{ query: string; items: SearchItem[] }>();
  const full = pills.length >= MAX_PILLS;
  const needle = query.trim();
  useEffect(() => {
    if (!open || needle === '') return;
    const controller = new AbortController();
    search
      .search(needle, { limit: CONTEXT_LIMIT, signal: controller.signal })
      .then((answer) => {
        setHits({ query: needle, items: answer.groups.flatMap((g) => g.items) });
      })
      .catch(() => undefined);
    return () => {
      controller.abort();
    };
  }, [open, needle, search]);
  const found = hits?.query === needle ? hits.items : undefined;
  return (
    <Popover
      open={open}
      onOpenChange={(next) => {
        setOpen(next);
        if (!next) setQuery('');
      }}
    >
      <PopoverTrigger
        title="Add context"
        // The mockup's `.btn.sm.ghost`, so Home's look (home.css) styles it as a button.
        className={cn(buttonVariants({ variant: 'ghost', size: 'sm' }), 'btn sm ghost')}
      >
        <Icon icon={Plus} size={14} />
        <span className="lp-ctxl">Context</span>
      </PopoverTrigger>
      <PopoverContent
        side="bottom"
        align="start"
        aria-label="Add context"
        className="lp-pop lp-ctxp w-85 max-w-[calc(100vw-2rem)] gap-px p-1.25"
      >
        <label className="thp-search mb-1 flex h-8 items-center gap-2 border-b border-line px-2 text-fg-3">
          <Icon icon={Search} size={14} className="flex-none" />
          <input
            // The popover is opened to type in it.
            // eslint-disable-next-line jsx-a11y/no-autofocus
            autoFocus
            aria-label="Search for context"
            placeholder={`Search ${things.map((thing) => thing.many).join(', ')}`}
            autoComplete="off"
            value={query}
            onChange={(event) => {
              setQuery(event.target.value);
            }}
            className="min-w-0 flex-1 bg-transparent text-md text-fg outline-none placeholder:text-fg-3"
          />
        </label>
        <div className="flex max-h-72 flex-col gap-px overflow-y-auto">
          {needle === '' ? (
            <p className="px-2.25 py-1.5 text-sm text-fg-3">Type to find {anyOf(things)}.</p>
          ) : found === undefined ? null : found.length === 0 ? (
            <p className="px-2.25 py-1.5 text-sm text-fg-3">Nothing matches</p>
          ) : (
            found.map((hit) => {
              const has = pills.some((p) => p.ref === hit.ref);
              const owner = refOwner(registry, hit.ref);
              return (
                <button
                  key={hit.ref}
                  type="button"
                  disabled={has || full}
                  onClick={() => {
                    onPick({ ref: hit.ref, title: hit.title, kind: hit.kind });
                    setOpen(false);
                    setQuery('');
                  }}
                  className="thp-opt flex min-h-7.5 w-full items-center gap-2 rounded-sm px-2.25 py-1.25 text-left text-md text-fg outline-none hover:bg-hover focus-visible:bg-hover disabled:cursor-default disabled:opacity-50 disabled:hover:bg-transparent"
                >
                  <Icon
                    icon={iconFor(owner?.icon) ?? FileText}
                    size={14}
                    className="flex-none text-fg-2"
                  />
                  <span className="flex-none font-mono text-sm text-fg-3">{hit.ref}</span>
                  <span className="min-w-0 flex-1 truncate">{hit.title}</span>
                  {has ? <Icon icon={Check} size={14} className="flex-none" /> : null}
                </button>
              );
            })
          )}
        </div>
        {full ? (
          <p className="border-t border-line px-2.25 pt-1.5 pb-0.5 text-sm text-fg-3">
            10 pills is the most one message can carry.
          </p>
        ) : null}
      </PopoverContent>
    </Popover>
  );
}

/**
 * The box (mockup `lpBox`; PRD-00 SHL-FR-141, plan E1, E2, E3, E13): one input, the mode switch
 * (only with two modes or more), the pills from `[[` and *+ Context*, dictation on the device and
 * Send. The mode's `Controls` render its chips and register its send; the shell passes the text and
 * the pills. Enter sends, Shift+Enter adds a line, Esc stops dictation, or a running answer (plan
 * E13). In Ask mode the placeholder says "Ask a follow-up" while an answer is shown (HL6). The last
 * mode picked in the
 * switch is remembered per person (never for a guest); a suggestion card fills the box and focuses
 * it (SHL-FR-143). The ⌘J overlay renders it too, with Ask alone (HL7).
 */
export function LaunchBox({
  modes,
  draft,
  rows = 2,
  escapeStops = true,
  refocus = false,
}: {
  modes: readonly ModeEntry[];
  draft: HomeBox;
  /** The input's rows while it is empty: two, on Home and in the ⌘J overlay (mockup `lpBox`). */
  rows?: number;
  /** Esc stops a running answer (Home, plan E13); in the ⌘J overlay Esc closes it instead. */
  escapeStops?: boolean;
  /**
   * Send puts the focus back in the input (the ⌘J overlay, mockup `lp-send`), so it never falls out
   * of the dialog when the Send button turns disabled.
   */
  refocus?: boolean;
}) {
  const { registry } = useShellServices();
  const ask = useAskSession();
  const { text, setText, pills, setPills, chooseMode, focusRequest } = draft;
  const mode = modes.find((m) => m.spec.id === draft.mode) ?? modes[0];
  const asking = mode?.spec.id === ASK_MODE_ID;
  const things = anyOf(useThings());
  const ofMode = mode?.spec.placeholder;
  const placeholder = asking
    ? askPlaceholder({
        followUp: ask?.followUp === true,
        others: modes.some((m) => m.spec.id !== ASK_MODE_ID),
        things,
      })
    : typeof ofMode === 'function'
      ? ofMode(things)
      : ofMode;
  const [caret, setCaret] = useState(0);
  /** Dictated words are not a `[[` query until the person types again (ADR-0127). */
  const [dictated, setDictated] = useState(false);
  const [submit, setSubmitState] = useState<LaunchSubmit | null>(null);
  const [notice, setNoticeState] = useState<ReactNode>(null);
  // Another mode (the switch, or a suggestion card): its controls register their own send and
  // notice, so the previous mode's are dropped before they could act on the new mode's box.
  const [shown, setShown] = useState(mode?.spec.id);
  if (shown !== mode?.spec.id) {
    setShown(mode?.spec.id);
    setSubmitState(null);
    setNoticeState(null);
  }
  const setSubmit = useCallback((next: LaunchSubmit | null) => {
    setSubmitState(next);
  }, []);
  const setNotice = useCallback((next: ReactNode) => {
    setNoticeState(next);
  }, []);
  const area = useRef<HTMLTextAreaElement>(null);
  const pending = submit?.pending === true;
  const ready = submit?.ready === true && !pending;
  const full = pills.length >= MAX_PILLS;

  const addPill = (hit: RefPick): void => {
    setPills((previous) => {
      if (previous.length >= MAX_PILLS || previous.some((p) => p.ref === hit.ref)) return previous;
      const kind = refOwner(registry, hit.ref)?.kind ?? hit.kind ?? null;
      return [...previous, { ref: hit.ref, kind, title: hit.title === '' ? null : hit.title }];
    });
  };

  const dictation = useDictation({
    textarea: area,
    value: text,
    disabled: pending,
    onChange: (next, at) => {
      setText(next);
      setCaret(at);
      setDictated(true);
    },
  });
  const refs = useRefPicker(
    area,
    text,
    caret,
    setText,
    setCaret,
    dictation.listening || dictated || full,
    addPill,
  );

  // A suggestion card filled the box (SHL-FR-143): the person reads it there and sends it.
  const [focused, setFocused] = useState(focusRequest);
  if (focused !== focusRequest) {
    setFocused(focusRequest);
    setCaret(text.length);
    setDictated(false);
  }
  useEffect(() => {
    if (focusRequest === 0) return;
    const el = area.current;
    if (!el) return;
    el.focus();
    el.setSelectionRange(el.value.length, el.value.length);
    el.scrollIntoView({ block: 'nearest' });
  }, [focusRequest]);

  // Autosize: grows with the text up to 260 px; an emptied box goes back to its rows.
  useLayoutEffect(() => {
    const el = area.current;
    if (!el) return;
    el.style.height = 'auto';
    if (text !== '' && el.scrollHeight > 0)
      el.style.height = `${String(Math.min(el.scrollHeight, MAX_HEIGHT))}px`;
  }, [text]);

  const send = (): void => {
    if (!ready) return;
    // Words still being recognised land in the box, not in the request.
    if (dictation.listening) dictation.stop();
    submit.send();
    if (refocus) area.current?.focus();
  };

  if (!mode) return null;
  const Controls = mode.spec.Controls;
  return (
    <div>
      <section
        aria-label={mode.spec.label}
        className="panel lp-box flex flex-col gap-3 rounded-md border border-line-2 bg-surface px-4 pt-3.5 pb-3 shadow-sm focus-within:border-[color-mix(in_oklab,var(--color-fg)_35%,var(--color-line-2))] max-[767px]:px-3 max-[767px]:pt-3 max-[767px]:pb-2.5"
      >
        <div className="relative">
          {refs.list}
          <div className="relative">
            <textarea
              ref={area}
              rows={rows}
              {...refs.aria}
              aria-label={mode.spec.inputLabel}
              placeholder={placeholder}
              readOnly={pending}
              value={text}
              className="block max-h-65 w-full resize-none bg-transparent p-0 text-[15px] leading-[1.55] text-fg outline-none placeholder:text-fg-3 max-[767px]:text-[16px]"
              onChange={(event) => {
                setText(event.target.value);
                setCaret(event.target.selectionStart);
                setDictated(false);
              }}
              onKeyDown={(event) => {
                if (event.nativeEvent.isComposing) return;
                if (refs.onKeyDown(event)) return;
                if (event.key === 'Enter' && !event.shiftKey) {
                  event.preventDefault();
                  send();
                  return;
                }
                // Esc stops a running answer (dictation takes its own Esc first; plan E13).
                if (
                  event.key === 'Escape' &&
                  escapeStops &&
                  asking &&
                  ask &&
                  ask.ask?.turns.at(-1)?.state === 'running'
                ) {
                  event.preventDefault();
                  ask.stop();
                }
              }}
            />
            <DictationGhost dictation={dictation} value={text} textarea={area} />
          </div>
        </div>
        <div className="lp-ctl flex flex-wrap items-center gap-2">
          {modes.length > 1 ? (
            <div
              role="group"
              aria-label="Mode"
              className="seg inline-flex flex-none rounded-[7px] border border-line-2 p-0.5"
            >
              {modes.map((m) => (
                <button
                  key={m.spec.id}
                  type="button"
                  aria-pressed={m === mode}
                  onClick={() => {
                    // The current mode keeps its registration.
                    if (m === mode) {
                      area.current?.focus();
                      return;
                    }
                    // The next mode's controls register their own send and notice.
                    setSubmit(null);
                    setNotice(null);
                    chooseMode(m.spec.id);
                    area.current?.focus();
                  }}
                  className={cn(
                    'inline-flex h-5.5 items-center rounded-[5px] px-2.5 text-[12px] font-medium text-fg-2 hover:text-fg max-[767px]:h-9',
                    m === mode && 'on bg-hover text-fg',
                  )}
                >
                  {m.spec.label}
                </button>
              ))}
            </div>
          ) : null}
          {pills.map((pill) => (
            <Pill
              key={pill.ref}
              pill={pill}
              icon={refOwner(registry, pill.ref)?.icon}
              onRemove={() => {
                setPills((previous) => previous.filter((p) => p.ref !== pill.ref));
              }}
            />
          ))}
          <ContextPicker
            pills={pills}
            onPick={(hit) => {
              addPill(hit);
              area.current?.focus();
            }}
          />
          <span className="spacer flex-1" />
          <DictationButton dictation={dictation} disabled={pending} />
          <Button variant="primary" size="sm" disabled={!ready} onClick={send}>
            Send
          </Button>
        </div>
        <Suspense fallback={null}>
          <Controls
            key={mode.spec.id}
            text={text}
            pills={pills}
            setSubmit={setSubmit}
            setNotice={setNotice}
          />
        </Suspense>
      </section>
      {notice ? <div className="mt-2 px-1">{notice}</div> : null}
    </div>
  );
}
