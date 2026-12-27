import { parseRef, refIdentity } from '@wrapt/api-client/refs';
import {
  Dialog,
  DialogBody,
  DialogContent,
  DialogDescription,
  DialogHeader,
  DialogTitle,
  Kbd,
} from '@wrapt/ui';
import { useQuery } from '@tanstack/react-query';
import { useNavigate, useRouter, useRouterState } from '@tanstack/react-router';
import { useEffect, useLayoutEffect, useMemo, useRef, useState } from 'react';
import { HomeBoxProvider, handOffToHome, useHomeBox, type BoxFill } from '@/shell/home/box-context';
// The look of Home's box and answer, which the overlay shows too (`.lp-ov`, Home Focus D11).
import '@/shell/home/home.css';
import type { ModeEntry } from '@/shell/home/launch-modes';
import { AnswerSection, LaunchBox } from '@/shell/home/LaunchBox';
import { fillPillTitles, pillOf } from '@/shell/home/pills';
import { useShortcutRuntime, useShortcuts, useShortcutScope } from '@/shell/keyboard/hooks';
import { formatKeys } from '@/shell/keyboard/keys';
import type { ModuleRegistry } from '@/shell/registry';
import { useShellServices } from '@/shell/services';
import { createVisitMatcher, type LocationMatch } from '@/shell/visits';
import { askListQuery, lastTurn, type AskList } from './api';
import { ago } from './ago';
import { ASK_MODE } from './mode';
import { useAskOverlayStore } from './overlay-store';
import { AskSessionProvider, useAskSession } from './session';

/** The overlay's one mode: the shell's Ask (mockup `lpBox('ov')`: no mode switch). */
const ASK_ALONE: readonly ModeEntry[] = [{ spec: ASK_MODE, module: 'shell' }];

/**
 * The entity the person has open (plan E14, E8; mockup `lpEntityPills`): the peek's ref when a peek
 * is open, else the entity page's, from the visits matcher over the resolved location. A key ref,
 * canonical; `undefined` on a page that is no entity.
 */
function openEntity(
  registry: ModuleRegistry,
  state: { location: { search: unknown }; matches: unknown },
): string | undefined {
  const peek = (state.location.search as { peek?: unknown }).peek;
  if (typeof peek === 'string') {
    const parsed = parseRef(peek);
    if (parsed.ok && parsed.value.type === 'key') return refIdentity(parsed.value);
  }
  return createVisitMatcher(registry)(state.matches as readonly LocationMatch[]);
}

/**
 * The person's last five questions (plan E14; mockup `.lp-recent`), newest first, while no answer is
 * shown. A row shows that ask's answer in place, and the box's pills become its last turn's context,
 * titled as the refs resolve for the person (mockup `lp-recent`), so a follow-up carries it.
 */
function RecentQuestions() {
  const { api, registry, refs: resolver } = useShellServices();
  const session = useAskSession();
  const box = useHomeBox();
  const list = useQuery(askListQuery(api));
  const [now] = useState(() => Date.now());
  // The ask opened from the list, until its context is in the box.
  const opened = useRef<string | null>(null);
  const shown = session?.ask;
  const context = lastTurn(shown)?.context;
  useEffect(() => {
    if (shown === undefined || context === undefined || shown.id !== opened.current) return;
    opened.current = null;
    box.setPills(() => context.map((ref) => pillOf(registry, ref, null)));
    fillPillTitles(resolver, context, box.setPills);
  }, [shown, context, box, registry, resolver]);

  if (!session || shown !== undefined || session.refusal !== null) return null;
  if (session.readFailed || session.sending) return null;
  const items: AskList['items'] = list.data?.items ?? [];
  if (items.length === 0) return null;
  return (
    <section aria-labelledby="ask-recent" className="flex flex-col gap-1">
      <h3 id="ask-recent" className="text-[11px] font-medium tracking-[0.06em] text-fg-3 uppercase">
        Recent questions
      </h3>
      <ul className="flex flex-col">
        {items.map((item) => (
          <li key={item.id} className="border-t border-line first:border-t-0">
            <button
              type="button"
              onClick={() => {
                opened.current = item.id;
                box.setText('');
                session.open(item.id);
              }}
              className="group flex w-full min-w-0 items-center gap-2.5 py-2.25 text-left text-md text-fg outline-none focus-visible:rounded-sm focus-visible:outline-2 focus-visible:outline-accent max-[767px]:min-h-10"
            >
              <span className="min-w-0 flex-1 truncate decoration-line-2 underline-offset-3 group-hover:underline">
                {item.question}
              </span>
              <span className="flex-none text-[12px] whitespace-nowrap text-fg-3">
                {ago(item.created_at, now)}
              </span>
            </button>
          </li>
        ))}
      </ul>
    </section>
  );
}

function OverlayBody() {
  const box = useHomeBox();
  return (
    <>
      <LaunchBox modes={ASK_ALONE} draft={box} rows={2} escapeStops={false} refocus />
      <div
        data-ask-overlay-scroll
        className="-mx-5 -mb-4 flex min-h-0 flex-1 flex-col gap-3.5 overflow-y-auto px-5 pb-4 empty:hidden"
      >
        <AnswerSection />
        <RecentQuestions />
      </div>
    </>
  );
}

/** The entity pill's title arrives as the ref resolves; a ref the person cannot read is dropped. */
function EntityPillTitle({ entity }: { entity: string | undefined }) {
  const box = useHomeBox();
  const { refs: resolver } = useShellServices();
  const done = useRef(false);
  useEffect(() => {
    if (done.current || entity === undefined) return;
    done.current = true;
    fillPillTitles(resolver, [entity], box.setPills, { drop: true });
  }, [entity, resolver, box.setPills]);
  return null;
}

/**
 * The ⌘J Ask overlay (plan home-launchpad E14, HL7; mockup `lpAskOverlay`; PRD-00 SHL-FR-147): HL6's
 * box (Ask alone, two rows), answer card and conversation (`useAsk`) in a dialog. It opens with the
 * palette's query, if any, and the entity the person has open as a pill; it answers in place, lists
 * the last five questions while no answer is shown, and closes with Esc, the Close button or ⌘J.
 * Every open starts a fresh box and conversation; closing puts the conversation away (a running
 * turn is stopped, as when Home is left). *Continue in a thread* hands the question and its refs to
 * Home's box, in Start a thread, and goes there (mockup `lp-continue`).
 */
export default function AskOverlay() {
  const open = useAskOverlayStore((s) => s.open);
  const seed = useAskOverlayStore((s) => s.seed);
  const closeAsk = useAskOverlayStore((s) => s.closeAsk);
  const { registry, platform } = useShellServices();
  const router = useRouter();
  const navigate = useNavigate();
  const handingOff = useRef(false);
  /** The overlay closed because the person went somewhere from it (a citation). */
  const leftFor = useRef(false);

  useShortcutScope('overlay:ask', open);
  const escape = useMemo(
    () =>
      open
        ? [
            {
              id: 'ask.close',
              keys: 'esc',
              scope: 'overlay:ask' as const,
              group: 'Dialogs',
              label: 'Close Ask',
              run: closeAsk,
            },
          ]
        : [],
    [open, closeAsk],
  );
  useShortcuts(escape);

  // Esc with the focus nowhere (on the body: a button that went away, a click on the scrim) closes
  // Ask alone. Base UI's dialogs each close on an Esc that reaches the document, so without this an
  // open peek or dialog below would close with it (plan E14: the peek stays).
  const { registry: shortcuts } = useShortcutRuntime();
  useEffect(() => {
    if (!open) return undefined;
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key !== 'Escape' || event.defaultPrevented || event.isComposing) return;
      if (event.target !== document.body && event.target !== document.documentElement) return;
      if (shortcuts.activeScopes()[0] !== 'overlay:ask') return;
      event.stopPropagation();
      event.preventDefault();
      closeAsk();
    };
    window.addEventListener('keydown', onKeyDown, true);
    return () => {
      window.removeEventListener('keydown', onKeyDown, true);
    };
  }, [open, closeAsk, shortcuts]);

  // Going somewhere from the overlay (a citation's peek or page; mockup `go()` clears `S.askO`)
  // closes it, so the destination is not left under the dialog. A layout
  // effect: the dialog has let go of the focus before the peek's title asks for it.
  const href = useRouterState({ select: (s) => s.location.href });
  const openedOn = useRef<string | null>(null);
  useLayoutEffect(() => {
    if (!open) {
      openedOn.current = null;
      return;
    }
    if (openedOn.current === null) {
      openedOn.current = href;
      return;
    }
    if (href === openedOn.current) return;
    leftFor.current = true;
    closeAsk();
  }, [open, href, closeAsk]);

  // The box of each open: the seed's text and the open entity, read once as it opens.
  const id = seed?.id;
  const initial = useMemo<BoxFill | null>(() => {
    if (id === undefined) return null;
    const entity = openEntity(registry, router.state);
    return {
      mode: ASK_MODE.id,
      text: seed?.text ?? '',
      pills: entity === undefined ? [] : [pillOf(registry, entity, null)],
    };
    // Read once per open (`id`); the router and the seed's text are read as they are then.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [id, registry]);

  const onFill = (fill: BoxFill): void => {
    handingOff.current = true;
    handOffToHome(fill);
    closeAsk();
    void navigate({ to: '/' } as never);
  };

  return (
    <Dialog
      open={open}
      onOpenChange={(next) => {
        if (!next) closeAsk();
      }}
      onOpenChangeComplete={(next) => {
        if (next) {
          handingOff.current = false;
          leftFor.current = false;
          return;
        }
        if (!leftFor.current) return;
        // Left for a citation: the focus goes to where the person went, the peek's title or the
        // page's heading, unless something there has taken it already.
        const active = document.activeElement;
        if (active && active !== document.body && active.isConnected) return;
        const target =
          document.querySelector<HTMLElement>(
            '[data-slot="drawer-content"] [data-slot="drawer-title"]',
          ) ?? document.querySelector<HTMLElement>('[data-view-heading]');
        target?.focus({ preventScroll: true });
      }}
    >
      <DialogContent
        data-ask-overlay
        initialFocus={() =>
          document.querySelector<HTMLTextAreaElement>('[data-ask-overlay] textarea') ?? true
        }
        finalFocus={() => {
          if (handingOff.current || leftFor.current) return false;
          const { invoker } = useAskOverlayStore.getState();
          if (invoker?.isConnected) return invoker;
          return document.querySelector<HTMLElement>('[data-view-heading]') ?? true;
        }}
        className="lp-ov h-auto w-[min(640px,calc(100%-32px))] self-start overflow-visible rounded-lg border border-line-2 p-0 shadow-md mt-[8vh] max-h-[calc(100%-8vh-12px)] @min-[600px]:mt-[14vh] @min-[600px]:max-h-[calc(100%-14vh-24px)] @min-[600px]:w-[min(640px,calc(100%-32px))] @min-[600px]:self-start"
      >
        <DialogHeader className="modal-h">
          <div className="flex items-center gap-2">
            <DialogTitle className="text-[16px]">Ask</DialogTitle>
            <Kbd>{formatKeys('mod+j', platform)[0]}</Kbd>
          </div>
          <DialogDescription className="text-[12.5px] text-fg-3">
            Answers come from what you can open in Wrapt, with their sources.
          </DialogDescription>
        </DialogHeader>
        <DialogBody className="min-h-0 flex-1 overflow-visible">
          {initial ? (
            <HomeBoxProvider key={id} initial={initial} onFill={onFill}>
              <AskSessionProvider>
                <EntityPillTitle entity={initial.pills[0]?.ref} />
                <OverlayBody />
              </AskSessionProvider>
            </HomeBoxProvider>
          ) : null}
        </DialogBody>
      </DialogContent>
    </Dialog>
  );
}
