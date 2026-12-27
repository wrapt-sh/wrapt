import { Kbd } from '@wrapt/ui';
import { useCallback, useEffect, useState } from 'react';
import { useAskAvailability } from '@/shell/ask/availability';
import { AskSessionProvider, useAskSession } from '@/shell/ask/session';
import { useShortcutRuntime } from '@/shell/keyboard/hooks';
import { formatKeys } from '@/shell/keyboard/keys';
import { ViewBarSlot } from '@/shell/sdk';
import { useShellServices } from '@/shell/services';
import { HomeBoxProvider } from './box-context';
import { Greeting } from './Greeting';
import { HomeSection } from './HomeSection';
import { JumpBackInList, useJumpBackIn } from './JumpBackIn';
import { AnswerSection, LaunchSection } from './LaunchBox';
import { LiveNowList, useLiveNow } from './LiveNow';
import { NeedsYouList, useNeedsYou } from './NeedsYou';
import { SetupList, useSetupWord } from './SetupList';
import { HomeSuggestionsProvider, SuggestionChips } from './Suggestions';
import { HomeLow, type ListKey, type Word } from './Words';
import './home.css';

/**
 * Home as Focus (mockup `vHome`, `home.css`; PRD-00 §5.5a, SHL-FR-140): a 776 px column in the look
 * of the new onboarding with the greeting, the box (SHL-FR-141) and the answer when there is one
 * (SHL-FR-142), the suggestions one line each under the box (SHL-FR-143), and at the bottom a row
 * of words, each with its count, that opens one list at a time over it: Needs you (SHL-FR-144),
 * Jump back in (SHL-FR-145, not for guests), Live now (SHL-FR-146) and, for an administrator with
 * steps to do, Finish setting up (SHL-FR-147). Without a box (a guest without Ask, no mode on)
 * Needs you leads, open under the greeting. The view bar keeps the subtitle and "⌘K search · ⌘J ask
 * from anywhere" (HL7).
 */
export function HomeScreen() {
  const { platform } = useShellServices();
  const search = formatKeys('mod+k', platform)[0];
  const ask = useAskAvailability().available ? formatKeys('mod+j', platform)[0] : undefined;
  return (
    <>
      <ViewBarSlot placement="tabs">
        <p className="min-w-0 max-w-[40vw] truncate text-sm text-fg-3 max-[1120px]:hidden">
          Ask, start work, or pick up where you left off
        </p>
      </ViewBarSlot>
      <ViewBarSlot placement="end">
        <p className="flex items-center gap-1.5 text-sm whitespace-nowrap text-fg-3 max-[1120px]:hidden">
          <span className="flex items-center gap-1.5">
            <Kbd>{search}</Kbd>
            search
          </span>
          {ask ? (
            <>
              <span aria-hidden="true">·</span>
              <span className="flex items-center gap-1.5">
                <Kbd>{ask}</Kbd>
                ask from anywhere
              </span>
            </>
          ) : null}
        </p>
      </ViewBarSlot>
      <HomeBoxProvider>
        <AskSessionProvider>
          <FocusPage />
        </AskSessionProvider>
      </HomeBoxProvider>
    </>
  );
}

/** Whether an Esc may close Home's open list (Home Focus plan D3; mockup `lpEsc`). */
function escapeClosesList(event: KeyboardEvent, overlay: boolean): boolean {
  if (event.key !== 'Escape' || event.defaultPrevented || event.isComposing) return false;
  // A palette, peek, dialog or the ⌘J overlay owns the key; a menu of the box closes first.
  if (overlay || document.querySelector('[data-slot="popover-content"]')) return false;
  const at = document.activeElement;
  return at === null || at === document.body || at.closest('[data-home-page]') !== null;
}

function FocusPage() {
  const { user } = useShellServices();
  const shortcuts = useShortcutRuntime();
  const session = useAskSession();
  // Every list's read runs with Home: each word shows its count before its list is opened.
  const needs = useNeedsYou();
  const jump = useJumpBackIn();
  const live = useLiveNow();
  const setup = useSetupWord(user.role === 'admin');
  // Whether the box shows; `undefined` while its modes still decide.
  const [box, setBox] = useState<boolean | undefined>(undefined);
  // The list the person opened or closed; until a word or Esc is used none is open, except without
  // a box: then Needs you leads (mockup `lpOpenList`).
  const [chosen, setChosen] = useState<ListKey | null | undefined>(undefined);
  const leading: ListKey | null = box === false ? 'needs' : null;

  const words: Word[] = [
    {
      key: 'needs',
      label: 'Needs you',
      count: needs.count,
      dot: needs.bad ? 'bad' : null,
      list: () => (
        <HomeSection title="Couldn't load Needs you">
          <NeedsYouList needs={needs} />
        </HomeSection>
      ),
    },
  ];
  if (!jump.hidden)
    words.push({
      key: 'jump',
      label: 'Jump back in',
      count: jump.query.isSuccess ? jump.rows.length : undefined,
      dot: null,
      list: () => (
        <HomeSection title="Couldn't load Jump back in">
          <JumpBackInList jump={jump} />
        </HomeSection>
      ),
    });
  words.push({
    key: 'live',
    label: 'Live now',
    count: live.loading || live.unread ? undefined : live.running,
    dot: live.running > 0 ? 'good' : null,
    list: () => (
      <HomeSection title="Couldn't load Live now">
        <LiveNowList live={live} />
      </HomeSection>
    ),
  });
  if (setup.shown)
    words.push({
      key: 'setup',
      label: 'Finish setting up',
      count: setup.progress,
      dot: null,
      list: () => (
        <HomeSection title="Couldn't load the setup steps">
          <SetupList setup={setup} />
        </HomeSection>
      ),
    });
  const wanted = chosen === undefined ? leading : chosen;
  const open = words.some((w) => w.key === wanted) ? wanted : null;

  // The word a toggle leaves the focus on, once the list has changed (mockup `lp-fold`).
  const [refocus, setRefocus] = useState<{ key: ListKey } | null>(null);
  useEffect(() => {
    if (!refocus) return;
    const word = document.getElementById(`lp-w-${refocus.key}`);
    word?.focus({ preventScroll: true });
    word?.scrollIntoView({ block: 'nearest' });
  }, [refocus]);
  const toggle = useCallback(
    (key: ListKey) => {
      setChosen(open === key ? null : key);
      setRefocus({ key });
    },
    [open],
  );
  // Esc closes the open list when nothing else takes it (mockup `lpEsc`).
  useEffect(() => {
    if (open === null) return undefined;
    const onKey = (event: KeyboardEvent) => {
      const overlay = shortcuts.registry.activeScopes().some((s) => s.startsWith('overlay:'));
      if (!escapeClosesList(event, overlay)) return;
      event.preventDefault();
      toggle(open);
    };
    window.addEventListener('keydown', onKey);
    return () => {
      window.removeEventListener('keydown', onKey);
    };
  }, [open, shortcuts, toggle]);
  // Taking a suggestion closes the list: the box takes the focus (mockup `lp-card`).
  const closeList = useCallback(() => {
    setChosen(null);
  }, []);

  const asked = session !== undefined && (session.ask !== undefined || session.refusal !== null);
  return (
    <HomeSuggestionsProvider onTake={closeList}>
      <div className="lp-outer" data-home-page>
        {live.hosts}
        <div
          className={['lp', asked && 'asked', box === false && 'nobox'].filter(Boolean).join(' ')}
        >
          <Greeting />
          <LaunchSection onShown={setBox} />
          <AnswerSection />
          {open === null ? <SuggestionChips /> : null}
          <HomeLow words={words} open={open} onToggle={toggle} />
        </div>
      </div>
    </HomeSuggestionsProvider>
  );
}
