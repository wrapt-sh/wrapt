import {
  createContext,
  use,
  useCallback,
  useEffect,
  useMemo,
  useState,
  type ReactNode,
} from 'react';
import { useCurrentProject } from '@/shell/projects/selectors';
import type { LaunchPill } from '@/shell/sdk/manifest';
import { useShellServices } from '@/shell/services';
import { readHomeMode, writeHomeMode } from './home-mode';
import { fillPillTitles } from './pill-titles';

/*
 * What the person put in Home's box, and its mode (plan E1, E9, E13). It lives above the box, so it
 * survives the box waiting for a mode, a mode's read failing and recovering, and the box's error
 * boundary, and so a suggestion card (SHL-FR-143) and the answer card's
 * *Continue in a thread* (HL6) can fill it. The pills are
 * dropped when the project changes: they name its entities.
 */

/** What a suggestion card puts in the box. */
export interface BoxFill {
  mode: string;
  text: string;
  pills: readonly LaunchPill[];
}

export interface HomeBox {
  text: string;
  setText: (text: string) => void;
  pills: readonly LaunchPill[];
  setPills: (update: (previous: readonly LaunchPill[]) => readonly LaunchPill[]) => void;
  /** The chosen mode's id; the box falls back to its first available mode. */
  mode: string | undefined;
  /** The person picked a mode in the switch: it is remembered (never for a guest). */
  chooseMode: (mode: string) => void;
  /** A card fills the box: its mode (not remembered), text and pills, then the box takes focus. */
  fill: (fill: BoxFill) => void;
  /** Bumped by every `fill` and `focus`: the box focuses its input when it changes. */
  focusRequest: number;
  /** Asks the box to take the focus, the caret at the end (*New question*, HL6). */
  focus: () => void;
}

const HomeBoxContext = createContext<HomeBox | null>(null);

/*
 * A fill handed to Home from elsewhere: the ⌘J overlay's *Continue in a thread* (HL7, mockup
 * `lp-continue`). Home's box takes it when it mounts, or at once when it is already mounted.
 */
let handedOff: BoxFill | null = null;
const handOffListeners = new Set<() => void>();

/** Hands `fill` to Home's box (the caller then goes to Home). */
export function handOffToHome(fill: BoxFill): void {
  handedOff = fill;
  for (const listener of [...handOffListeners]) listener();
}

export interface HomeBoxProviderProps {
  children: ReactNode;
  /**
   * A box of its own that starts with this fill and takes the focus (the ⌘J overlay, HL7). Its
   * mode is not remembered, and it takes no fill handed to Home.
   */
  initial?: BoxFill;
  /** Where `fill` goes instead of this box (the overlay hands *Continue in a thread* to Home). */
  onFill?: (fill: BoxFill) => void;
}

export function HomeBoxProvider({ children, initial, onFill }: HomeBoxProviderProps) {
  const { user, refs: resolver } = useShellServices();
  const project = useCurrentProject()?.slug;
  const [text, setText] = useState(initial?.text ?? '');
  const [pills, setPillsState] = useState<readonly LaunchPill[]>(initial?.pills ?? []);
  const [mode, setMode] = useState<string | undefined>(() =>
    initial ? initial.mode : readHomeMode(user),
  );
  const [focusRequest, setFocusRequest] = useState(initial ? 1 : 0);
  const [scope, setScope] = useState(project);
  if (scope !== project) {
    setScope(project);
    setPillsState([]);
  }
  const setPills = useCallback(
    (update: (previous: readonly LaunchPill[]) => readonly LaunchPill[]) => {
      setPillsState(update);
    },
    [],
  );
  const remember = initial === undefined;
  const chooseMode = useCallback(
    (next: string) => {
      setMode(next);
      if (remember) writeHomeMode(user, next);
    },
    [user, remember],
  );
  const focus = useCallback(() => {
    setFocusRequest((n) => n + 1);
  }, []);
  const fillHere = useCallback((next: BoxFill) => {
    setMode(next.mode);
    setText(next.text);
    setPillsState(next.pills);
    setFocusRequest((n) => n + 1);
  }, []);
  const fill = onFill ?? fillHere;
  // Home's own box takes a fill handed to it; pills without a title get theirs as they resolve.
  useEffect(() => {
    if (!remember) return undefined;
    const take = () => {
      const next = handedOff;
      if (!next) return;
      handedOff = null;
      fillHere(next);
      fillPillTitles(
        resolver,
        next.pills.filter((p) => p.title === null).map((p) => p.ref),
        setPillsState,
      );
    };
    take();
    handOffListeners.add(take);
    return () => {
      handOffListeners.delete(take);
    };
  }, [remember, fillHere, resolver]);
  const value = useMemo<HomeBox>(
    () => ({ text, setText, pills, setPills, mode, chooseMode, fill, focusRequest, focus }),
    [text, pills, setPills, mode, chooseMode, fill, focusRequest, focus],
  );
  return <HomeBoxContext value={value}>{children}</HomeBoxContext>;
}

export function useHomeBox(): HomeBox {
  const box = use(HomeBoxContext);
  if (!box) throw new Error('useHomeBox outside HomeBoxProvider');
  return box;
}
