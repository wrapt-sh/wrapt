import { ApiError } from '@wrapt/api-client/query';
import { QueryErrorResetBoundary } from '@tanstack/react-query';
import {
  Component,
  Suspense,
  useMemo,
  useState,
  type ComponentType,
  type ErrorInfo,
  type ReactNode,
} from 'react';
import type { HomeSourceClock, ModuleId, SlotComponent } from '@/shell/sdk/manifest';

/*
 * Home's headless module sources (plan E9, E10; C16 `homeSuggestions`, `homeLive`): the shell mounts
 * each module's source in its own error boundary, collects what it reports, and knows which sources
 * are still loading or failed, so one module's failure never hides another's (SHL-FR-100).
 */

/**
 * What a source calls with its list. Live now's sources also say how many things they have running
 * (`LiveSourceProps.report`, Home Focus plan D7); a suggestion source leaves it out.
 */
export type Report<T> = (items: readonly T[], running?: number) => void;

/** A source of one module, as a manifest slot gives it. */
export interface HomeSource<T> {
  module: ModuleId;
  Source: SlotComponent<HomeSourceClock & { report: Report<T> }>;
}

/** Where a source stands: loading until its first report, then its items, or failed. */
export type SourceState<T> =
  | { status: 'pending' }
  | { status: 'ready'; items: readonly T[]; running?: number | undefined }
  | { status: 'failed'; retry: () => void };

/**
 * Whether a source's error says the person may not read its data (`403`, `404`): the module has
 * nothing for them, which is not a failure (SHL-FR-100's "no access" state; a guest).
 */
const noAccess = (error: unknown): boolean =>
  error instanceof ApiError && (error.status === 403 || error.status === 404);

class SourceBoundary extends Component<
  {
    children: ReactNode;
    module: ModuleId;
    onFail: (again: () => void) => void;
    onNoAccess: () => void;
  },
  { failed: boolean }
> {
  override state = { failed: false };
  static getDerivedStateFromError() {
    return { failed: true };
  }
  override componentDidCatch(error: unknown, info: ErrorInfo): void {
    if (noAccess(error)) {
      this.props.onNoAccess();
      return;
    }
    console.error(`The Home source of ${this.props.module} failed`, error, info.componentStack);
    this.props.onFail(() => {
      this.setState({ failed: false });
    });
  }
  override render() {
    return this.state.failed ? null : this.props.children;
  }
}

function SourceHost<T>({
  source,
  clock,
  report,
  onFail,
}: {
  source: HomeSource<T>;
  clock: HomeSourceClock;
  report: Report<T>;
  onFail: (retry: () => void) => void;
}) {
  const Source = source.Source as ComponentType<HomeSourceClock & { report: Report<T> }>;
  return (
    <QueryErrorResetBoundary>
      {({ reset }) => (
        <SourceBoundary
          module={source.module}
          onNoAccess={() => {
            report([]);
          }}
          onFail={(again) => {
            onFail(() => {
              reset();
              again();
            });
          }}
        >
          <Suspense fallback={null}>
            <Source report={report} today={clock.today} timeZone={clock.timeZone} />
          </Suspense>
        </SourceBoundary>
      )}
    </QueryErrorResetBoundary>
  );
}

const same = (a: unknown, b: unknown): boolean => JSON.stringify(a) === JSON.stringify(b);

/**
 * Mounts `sources` (render `hosts` anywhere: the sources draw nothing) and returns each one's state,
 * in the order of `sources`. A source that reports the same list again does not re-render Home.
 */
export function useHomeSources<T>(
  sources: readonly HomeSource<T>[],
  clock: HomeSourceClock,
): { hosts: ReactNode; states: readonly { module: ModuleId; state: SourceState<T> }[] } {
  const [states, setStates] = useState<Readonly<Record<string, SourceState<T>>>>({});
  // One stable `report` and `fail` per module: a source's effects depend on `report`.
  const callbacks = useMemo(
    () =>
      new Map(
        sources.map((source) => {
          const module = source.module;
          const report: Report<T> = (items, running) => {
            setStates((previous) => {
              const now = previous[module];
              if (now?.status === 'ready' && same(now.items, items) && now.running === running)
                return previous;
              return { ...previous, [module]: { status: 'ready', items, running } };
            });
          };
          const fail = (again: () => void) => {
            setStates((previous) => ({
              ...previous,
              [module]: {
                status: 'failed',
                retry: () => {
                  setStates((current) => ({ ...current, [module]: { status: 'pending' } }));
                  again();
                },
              },
            }));
          };
          return [module, { report, fail }] as const;
        }),
      ),
    [sources],
  );
  const hosts = (
    <>
      {sources.map((source) => {
        const entry = callbacks.get(source.module);
        if (!entry) return null;
        const { report, fail } = entry;
        return (
          <SourceHost
            key={source.module}
            source={source}
            clock={clock}
            report={report}
            onFail={fail}
          />
        );
      })}
    </>
  );
  const ordered = useMemo(
    () =>
      sources.map((source) => ({
        module: source.module,
        state: states[source.module] ?? ({ status: 'pending' } as const),
      })),
    [sources, states],
  );
  return { hosts, states: ordered };
}

/**
 * The items of the ready sources, sorted by `rank` (stable: ties keep the order of `sources`,
 * then each source's own order).
 */
export function byRank<T extends { rank: number }>(
  states: readonly { state: SourceState<T> }[],
): T[] {
  return states
    .flatMap(({ state }, source) =>
      state.status === 'ready' ? state.items.map((item, index) => ({ item, source, index })) : [],
    )
    .sort((a, b) => a.item.rank - b.item.rank || a.source - b.source || a.index - b.index)
    .map((entry) => entry.item);
}

/**
 * How many things the ready sources have running (Live now's word, SHL-FR-146): each source's
 * `running`, or the number of its rows when it did not say.
 */
export function runningOf<T>(states: readonly { state: SourceState<T> }[]): number {
  return states.reduce(
    (sum, { state }) =>
      state.status === 'ready' ? sum + (state.running ?? state.items.length) : sum,
    0,
  );
}
