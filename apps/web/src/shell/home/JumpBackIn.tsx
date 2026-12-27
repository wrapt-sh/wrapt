import { auxKey, ApiError } from '@wrapt/api-client/query';
import { Icon } from '@wrapt/ui';
import { FileText } from 'lucide-react';
import { hashKey, useQuery, useQueryClient, type QueryKey } from '@tanstack/react-query';
import { useEffect } from 'react';
import type { PlatformApi } from '@/data/api';
import { getDataLayer } from '@/data/current';
import { MAX_RESENDS } from '@/data/queries';
import { EntityLink } from '@/shell/entity/EntityLink';
import { iconFor } from '@/shell/frame/icons';
import { fullTime } from '@/shell/inbox/time';
import { useProjectSlug } from '@/shell/projects/selectors';
import type { RefResolver } from '@/shell/refs/types';
import { useShellServices } from '@/shell/services';
import { ErrorState } from '@/shell/states/States';
import { onVisitRecorded } from '@/shell/visit-events';
import { ListLoading } from './HomeSection';
import { refOwner } from './launch-modes';

/** The rows Jump back in shows (SHL-FR-145). */
export const JUMP_BACK_IN_ROWS = 5;
/** The visits it reads, so a few unavailable ones leave five to show (plan HL5). */
export const JUMP_BACK_IN_VISITS = 8;

const MINUTE = 60_000;
const HOUR = 60 * MINUTE;
const DAY = 24 * HOUR;

/** `timeZone` when Intl knows it, else `undefined` (the device's zone). */
function knownZone(timeZone: string | null | undefined): string | undefined {
  if (!timeZone) return undefined;
  try {
    new Intl.DateTimeFormat('en-US', { timeZone });
    return timeZone;
  } catch {
    return undefined;
  }
}

/** The calendar date of `at` in `timeZone`, as a day number. */
function dayNumber(at: Date, timeZone: string | undefined): number {
  const parts = new Intl.DateTimeFormat('en-US', {
    year: 'numeric',
    month: 'numeric',
    day: 'numeric',
    timeZone,
  }).formatToParts(at);
  const part = (type: string) => Number(parts.find((p) => p.type === type)?.value);
  return Date.UTC(part('year'), part('month') - 1, part('day')) / DAY;
}

/** "Oct 13", or "Dec 31, 2025" in another year than `now`'s. */
function shortDate(at: Date, now: Date, timeZone: string | undefined): string {
  const yearOf = (d: Date) =>
    new Intl.DateTimeFormat('en-US', { year: 'numeric', timeZone }).format(d);
  return new Intl.DateTimeFormat('en-US', {
    month: 'short',
    day: 'numeric',
    ...(yearOf(at) === yearOf(now) ? {} : { year: 'numeric' }),
    timeZone,
  }).format(at);
}

/**
 * When a visit was, as Jump back in says it (SHL-FR-145; mockup `lpJump`): "now", "12 min",
 * "1 h" within a day, then by calendar day in the person's time zone "yesterday" and "3 d", and a
 * date ("Oct 13", with the year when it is not this year) from a week on.
 */
export function visitedAgo(visitedAt: string, now: Date, timeZone: string | null | undefined) {
  const at = new Date(visitedAt);
  if (Number.isNaN(at.getTime())) return '';
  const age = now.getTime() - at.getTime();
  if (age < MINUTE) return 'now';
  if (age < HOUR) return `${String(Math.floor(age / MINUTE))} min`;
  if (age < DAY) return `${String(Math.floor(age / HOUR))} h`;
  const zone = knownZone(timeZone);
  const days = dayNumber(now, zone) - dayNumber(at, zone);
  if (days <= 1) return 'yesterday';
  if (days < 7) return `${String(days)} d`;
  return shortDate(at, now, zone);
}

/** One row: the ref the person opened, its current title, and when. */
export interface JumpRow {
  ref: string;
  title: string;
  visitedAt: string;
}

/**
 * The person's visits in `project`, newest first, each resolved again for its current title (the
 * server keeps refs only; resolving applies access at display time). A ref that is not readable
 * now (unavailable, restricted, deleted, merged) is skipped, so the next one takes its place. A
 * ref whose resolve fails is skipped too; when none could be resolved, the panel says it could not
 * load rather than that there is nothing.
 */
async function loadRows(
  api: Pick<PlatformApi, 'listVisits'>,
  refs: RefResolver,
  project: string | undefined,
  signal: AbortSignal,
): Promise<JumpRow[]> {
  const list = await api.listVisits({ project, limit: JUMP_BACK_IN_VISITS, signal });
  let failure: Error | undefined;
  const resolved = await Promise.all(
    list.items.map(async (visit) => {
      try {
        const answer = await refs.resolve(visit.ref, { signal });
        const readable = answer.state === 'active' || answer.state === 'archived';
        return readable ? { visit, answer } : null;
      } catch (error) {
        if (signal.aborted) throw error;
        failure ??= error instanceof Error ? error : new Error('Could not resolve a recent item');
        return null;
      }
    }),
  );
  // An alias and its target are one entity: the newer visit stands for both.
  const seen = new Set<string>();
  const rows: JumpRow[] = [];
  for (const entry of resolved) {
    if (entry === null || seen.has(entry.answer.canonical_ref)) continue;
    seen.add(entry.answer.canonical_ref);
    rows.push({
      ref: entry.visit.ref,
      title: entry.answer.title ?? entry.visit.ref,
      visitedAt: entry.visit.visited_at,
    });
  }
  if (rows.length === 0 && failure !== undefined) throw failure;
  return rows.slice(0, JUMP_BACK_IN_ROWS);
}

/**
 * ADR-0021's read rules, as the shared `queryFn` of `data/queries.ts` applies them (this read is a
 * list plus a resolve per ref, so it cannot go through one `Fetcher`): it notes the query's read
 * epoch and the authorization generation, and reads again when either moved while it ran, so an
 * answer from before an invalidation or an access change is never kept. After `MAX_RESENDS` a
 * moved generation fails the read (retryable: the retry starts in the new generation), and a
 * moved epoch returns the last answer and invalidates the query once more.
 */
async function guardedRead(queryKey: QueryKey, read: () => Promise<JumpRow[]>) {
  const { generation, readEpochs } = getDataLayer();
  const hash = hashKey(queryKey);
  for (let attempt = 0; ; attempt++) {
    const epoch = readEpochs.current(hash);
    const gen = generation.current();
    const rows = await read();
    const epochMoved = readEpochs.current(hash) !== epoch;
    const genMoved = generation.current() !== gen;
    if (!epochMoved && !genMoved) return rows;
    if (attempt >= MAX_RESENDS) {
      if (genMoved) {
        throw new ApiError({ kind: 'network', status: 0, message: 'Access changed while loading' });
      }
      setTimeout(() => void readEpochs.invalidate({ queryKey, exact: true }), 0);
      return rows;
    }
  }
}

/** Every Jump back in query, whatever its project. */
const JUMP_BACK_IN_QUERIES = { queryKey: auxKey('shell', 'jump-back-in') };

/** Jump back in's query: the visits of `project` (the current one while isolation is on). */
function jumpBackInQuery(
  api: Pick<PlatformApi, 'listVisits'>,
  refs: RefResolver,
  project: string | undefined,
) {
  const queryKey = auxKey('shell', 'jump-back-in', {
    project: project ?? null,
    limit: JUMP_BACK_IN_VISITS,
  });
  return {
    queryKey,
    queryFn: ({ signal }: { signal: AbortSignal }) =>
      guardedRead(queryKey, () => loadRows(api, refs, project, signal)),
    // Read again each time Home opens: the list changes with every entity the person opens.
    gcTime: 0,
  };
}

/**
 * What keeps the panel current while Home stays open; visits have no realtime topic.
 * - An access change (a quarantine or a resync) clears the titles on screen and cancels a read in
 *   flight, then reads again (ID2 D10: auxiliary data without a topic is cleared).
 * - A visit the server has just recorded (a peek opened from Home) reads the list again.
 */
function useJumpBackInFreshness(enabled: boolean) {
  const queryClient = useQueryClient();
  useEffect(() => {
    if (!enabled) return;
    const layer = getDataLayer();
    const offAccess = layer.onAccessChange(() => {
      void queryClient.resetQueries(JUMP_BACK_IN_QUERIES);
    });
    const offVisit = onVisitRecorded(() => {
      void layer.readEpochs.invalidate(JUMP_BACK_IN_QUERIES);
    });
    return () => {
      offAccess();
      offVisit();
    };
  }, [enabled, queryClient]);
}

/**
 * What the Jump back in word needs (Home Focus plan D3, D6): the person's recent items in the
 * project, kept current, and whether the word shows at all. Guests have no visits, so a guest, and
 * anyone the server refuses visits, has no word. Mounted with Home: the word shows how many rows.
 */
export function useJumpBackIn() {
  const { api, refs, user } = useShellServices();
  const project = useProjectSlug();
  const guest = user.role === 'guest';
  const query = useQuery({ ...jumpBackInQuery(api, refs, project), enabled: !guest });
  useJumpBackInFreshness(!guest);
  const hidden = guest || (query.error instanceof ApiError && query.error.kind === 'forbidden');
  return { query, hidden, rows: query.data ?? [] };
}
export type JumpBackInData = ReturnType<typeof useJumpBackIn>;

/**
 * Jump back in, opened from its word (mockup `lpJumpRow`; PRD-00 SHL-FR-145, plan HL5 and E8, Home
 * Focus D6): the five items the person opened most recently in the current project, each with the
 * icon of its module, its title, then its key (not for a company) and the relative time. A row is a
 * link to the entity (ADR-0026: a click opens the peek, Shift-click the page).
 */
export function JumpBackInList({ jump }: { jump: JumpBackInData }) {
  const { bootstrap, registry } = useShellServices();
  const { query, rows } = jump;
  if (query.isError) {
    return (
      <div className="lp-fold-state">
        <ErrorState
          title="Couldn't load recent items"
          onRetry={() => {
            void query.refetch();
          }}
        />
      </div>
    );
  }
  if (query.isPending) return <ListLoading label="Loading recent items…" />;
  if (rows.length === 0) return <p className="lp-none">Items you open will show here.</p>;
  const zone = bootstrap.preferences.time_zone ?? bootstrap.user.timezone;
  const now = new Date();
  return (
    <ul className="lp-list">
      {rows.map((row) => {
        const owner = refOwner(registry, row.ref);
        const key = owner?.kind !== 'company';
        return (
          <li key={row.ref} className="lp-it" data-ref={row.ref}>
            <EntityLink
              refId={row.ref}
              className="lp-it-m"
              title={key ? `${row.title} · ${row.ref}` : row.title}
            >
              <Icon icon={iconFor(owner?.icon) ?? FileText} size={17} />
              <span className="lp-it-w">
                <span data-jump-title className="lp-it-t">
                  {row.title}
                </span>
                <span className="lp-it-s end">
                  {key ? (
                    <span data-jump-key className="lp-it-k">
                      {`${row.ref} · `}
                    </span>
                  ) : null}
                  <time dateTime={row.visitedAt} title={fullTime(row.visitedAt)}>
                    {visitedAgo(row.visitedAt, now, zone)}
                  </time>
                </span>
              </span>
            </EntityLink>
          </li>
        );
      })}
    </ul>
  );
}
