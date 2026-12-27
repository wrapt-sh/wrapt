import { Icon } from '@wrapt/ui';
import { QueryErrorResetBoundary } from '@tanstack/react-query';
import { FileText, X } from 'lucide-react';
import {
  Component,
  createContext,
  use,
  useEffect,
  useMemo,
  useState,
  type ErrorInfo,
  type ReactNode,
} from 'react';
import { useAskSession } from '@/shell/ask/session';
import { iconFor } from '@/shell/frame/icons';
import { useProjectModules } from '@/shell/projects/current';
import type { Suggestion } from '@/shell/sdk/manifest';
import { useShellServices } from '@/shell/services';
import { useHomeBox } from './box-context';
import { useHomeClock, nextDate } from './clock';
import { readDismissed, writeDismissed, type Dismissal } from './dismissed';
import { Availability, modesKey, refOwner, useLaunchModes } from './launch-modes';
import { byRank, useHomeSources, type HomeSource, type SourceState } from './sources';

/** At most this many suggestions (plan E9). */
export const MAX_SUGGESTIONS = 4;

const dismissKey = (s: Pick<Suggestion, 'module' | 'id'>): string => `${s.module}:${s.id}`;

/**
 * The suggestions to show (plan E9): those whose mode is available and that are not dismissed, by
 * rank, one per ref (the better-ranked one wins), at most four.
 */
export function chooseSuggestions(
  ranked: readonly Suggestion[],
  available: ReadonlySet<string>,
  dismissed: ReadonlySet<string>,
): Suggestion[] {
  const refs = new Set<string>();
  const out: Suggestion[] = [];
  for (const item of ranked) {
    if (!available.has(item.prefill.mode) || dismissed.has(dismissKey(item))) continue;
    if (refs.has(item.ref)) continue;
    refs.add(item.ref);
    out.push(item);
    if (out.length === MAX_SUGGESTIONS) break;
  }
  return out;
}

/* ------------------------------------------------------------------------------------------------
 * The suggestions of Home (PRD-00 SHL-FR-143; Home Focus plan D5): one list, shared by the chips
 * under the box and by Needs you, where a suggestion about an item is that item's action
 * (SHL-FR-144). The sources mount only while some launch mode is available (plan E9), each in its
 * own boundary; the dismissals (`wrapt.home.dismissed`, never for a guest) live here, so hiding a
 * suggestion in one place hides it in the other.
 */

export interface HomeSuggestions {
  /** The suggestions shown: mode available, not dismissed, one per ref, at most four. */
  cards: readonly Suggestion[];
  /** Reads the failed sources again, when no suggestion could be shown because of them. */
  retry: (() => void) | null;
  /** Fills the box with the suggestion (mode, text, pills), focuses it and closes the open list. */
  take: (item: Suggestion) => void;
  /** Hides the suggestion until tomorrow and keeps the focus on the page (mockup `lpAfterDismiss`). */
  dismiss: (item: Suggestion) => void;
}

const HomeSuggestionsContext = createContext<HomeSuggestions>({
  cards: [],
  retry: null,
  take: () => undefined,
  dismiss: () => undefined,
});

/** Home's suggestions; an empty list outside the provider. */
export function useHomeSuggestions(): HomeSuggestions {
  return use(HomeSuggestionsContext);
}

/** What the mounted sources say, or that the suggestions could not be set up at all. */
type Found =
  | { kind: 'sources'; states: readonly { state: SourceState<Suggestion> }[]; available: string }
  | { kind: 'failed'; retry: () => void };

/**
 * Where the focus goes once a suggestion's × is gone (mockup `lpAfterDismiss`): the other control
 * of the same ref (the Needs you row of a chip, or the chip of a row), else the first chip, else the
 * first row of the open list, else the box.
 */
function focusAfterDismiss(ref: string): void {
  const page = document.querySelector('[data-home-page]');
  if (!page) return;
  const target =
    page.querySelector<HTMLElement>(`[data-ref="${CSS.escape(ref)}"] button`) ??
    page.querySelector<HTMLElement>('.lp-chip button') ??
    page.querySelector<HTMLElement>('.lp-it button, .lp-it a') ??
    page.querySelector<HTMLElement>('[data-home-box] textarea');
  target?.focus({ preventScroll: true });
}

export function HomeSuggestionsProvider({
  children,
  onTake,
}: {
  children: ReactNode;
  /** Called after a suggestion filled the box: Home closes the open list (mockup `lp-card`). */
  onTake?: () => void;
}) {
  const { user, registry } = useShellServices();
  const clock = useHomeClock();
  const box = useHomeBox();
  const ask = useAskSession();
  const [found, setFound] = useState<Found | null>(null);
  // The dismissals of this visit; a guest's live only here (plan E13: never written for a guest).
  const [hidden, setHidden] = useState<readonly Dismissal[]>(() =>
    readDismissed(user, clock.today),
  );
  const [refocus, setRefocus] = useState<{ ref: string } | null>(null);
  const dismissed = useMemo(
    () => new Set(hidden.filter((d) => d.until > clock.today).map((d) => d.id)),
    [hidden, clock.today],
  );

  useEffect(() => {
    if (refocus) focusAfterDismiss(refocus.ref);
  }, [refocus]);

  const value = useMemo<HomeSuggestions>(() => {
    const states = found?.kind === 'sources' ? found.states : [];
    const available = new Set(found?.kind === 'sources' ? found.available.split(' ') : []);
    const cards = chooseSuggestions(byRank(states), available, dismissed);
    // With no suggestion to show, a source that failed is said with Retry (SHL-FR-100); while
    // sources still load, or when none has one, nothing is said.
    const failed = states.flatMap(({ state }) => (state.status === 'failed' ? [state.retry] : []));
    const loading = states.some(({ state }) => state.status === 'pending');
    const retry =
      found?.kind === 'failed'
        ? found.retry
        : cards.length === 0 && failed.length > 0 && !loading
          ? () => {
              for (const again of failed) again();
            }
          : null;
    return {
      cards,
      retry,
      take: (item) => {
        // A suggestion starts a new job: the answer shown is put away (mockup `lp-card`).
        ask?.reset();
        box.fill({
          mode: item.prefill.mode,
          text: item.prefill.text,
          pills: item.prefill.pills.map((pill) => ({
            ref: pill.ref,
            kind: refOwner(registry, pill.ref)?.kind ?? null,
            title: pill.title,
          })),
        });
        onTake?.();
      },
      dismiss: (item) => {
        const next = [
          ...hidden.filter((d) => d.until > clock.today && d.id !== dismissKey(item)),
          { id: dismissKey(item), until: nextDate(clock.today) },
        ];
        setHidden(next);
        writeDismissed(user, next);
        setRefocus({ ref: item.ref });
      },
    };
  }, [found, dismissed, hidden, clock.today, ask, box, registry, onTake, user]);

  return (
    <HomeSuggestionsContext value={value}>
      {children}
      <SuggestionEngine publish={setFound} />
    </HomeSuggestionsContext>
  );
}

class EngineBoundary extends Component<
  { children: ReactNode; onFail: (again: () => void) => void },
  { failed: boolean }
> {
  override state = { failed: false };
  static getDerivedStateFromError() {
    return { failed: true };
  }
  override componentDidCatch(error: unknown, info: ErrorInfo): void {
    console.error("Home's suggestions failed", error, info.componentStack);
    this.props.onFail(() => {
      this.setState({ failed: false });
    });
  }
  override render() {
    return this.state.failed ? null : this.props.children;
  }
}

/**
 * Mounts the modules' `homeSuggestions` sources while a launch mode is available, and tells the
 * provider what they report. With no mode available no source is mounted (plan E9).
 */
function SuggestionEngine({ publish }: { publish: (found: Found | null) => void }) {
  const modes = useLaunchModes();
  useEffect(() => {
    if (modes.length === 0) publish(null);
  }, [modes.length, publish]);
  if (modes.length === 0) return null;
  return (
    <QueryErrorResetBoundary>
      {({ reset }) => (
        <EngineBoundary
          key={modesKey(modes)}
          onFail={(again) => {
            publish({
              kind: 'failed',
              retry: () => {
                publish(null);
                reset();
                again();
              },
            });
          }}
        >
          <Availability modes={modes} done={[]}>
            {(probed) => {
              const available = probed
                .filter((p) => p.availability.available)
                .map((p) => p.entry.spec.id);
              return available.length === 0 ? (
                <Publish publish={publish} />
              ) : (
                <Sources available={available.join(' ')} publish={publish} />
              );
            }}
          </Availability>
        </EngineBoundary>
      )}
    </QueryErrorResetBoundary>
  );
}

/** No mode is available: no suggestion. */
function Publish({ publish }: { publish: (found: Found | null) => void }) {
  useEffect(() => {
    publish(null);
  }, [publish]);
  return null;
}

function Sources({
  available,
  publish,
}: {
  available: string;
  publish: (found: Found | null) => void;
}) {
  const modules = useProjectModules();
  const clock = useHomeClock();
  const sources = useMemo(
    () =>
      modules.flatMap((m): HomeSource<Suggestion>[] =>
        m.homeSuggestions ? [{ module: m.id, Source: m.homeSuggestions }] : [],
      ),
    [modules],
  );
  const { hosts, states } = useHomeSources(sources, clock);
  useEffect(() => {
    publish({ kind: 'sources', states, available });
  }, [states, available, publish]);
  useEffect(
    () => () => {
      publish(null);
    },
    [publish],
  );
  return hosts;
}

/**
 * The suggestions under the box, one line each (mockup `.lp-chips`, Focus; SHL-FR-143): the icon of
 * the ref's module, the job in a few words, why now and the ×. Its tooltip is the whole job. A
 * suggestion leaves the line while its ref is a pill in the box. With no suggestion because the
 * sources failed, one quiet line says so with Retry (SHL-FR-100).
 */
export function SuggestionChips() {
  const { registry } = useShellServices();
  const { cards, retry, take, dismiss } = useHomeSuggestions();
  const { pills } = useHomeBox();
  const shown = cards.filter((item) => !pills.some((p) => p.ref === item.ref));
  if (shown.length === 0) {
    return retry ? (
      <div className="lp-chips-error" role="status">
        <span>Couldn&apos;t load the suggestions</span>
        <button type="button" className="lp-link" onClick={retry}>
          Retry
        </button>
      </div>
    ) : null;
  }
  return (
    <div className="lp-chips" role="group" aria-label="Suggested for you">
      {shown.map((item) => (
        <span
          key={dismissKey(item)}
          className="lp-chip"
          data-ref={item.ref}
          data-suggestion={dismissKey(item)}
        >
          <button
            type="button"
            className="lp-chip-b"
            data-suggestion-fill
            title={`${item.title}. Fills the box; you send it.`}
            onClick={() => {
              take(item);
            }}
          >
            <Icon icon={iconFor(refOwner(registry, item.ref)?.icon) ?? FileText} size={15} />
            <span className="lp-ell">{item.short}</span>
            {item.reason ? (
              <>
                {' '}
                <span className="lp-chip-w">{item.reason}</span>
              </>
            ) : null}
          </button>
          <button
            type="button"
            className="lp-x"
            aria-label={`Hide “${item.short}” until tomorrow`}
            title="Hide until tomorrow"
            onClick={() => {
              dismiss(item);
            }}
          >
            <Icon icon={X} size={14} />
          </button>
        </span>
      ))}
    </div>
  );
}
