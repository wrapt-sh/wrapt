import type { RunnerServer, ServerProvider, ServerUsage } from '@wrapt/api-client/platform';

/*
 * The words of a temporary runner (OV5c; mockup `burst-runners.js`: `buDur`, `buMoney`, `buCost*`,
 * `buUse`). Durations are measured between two times the server sent (`as_of` and `idle_since`),
 * never against the browser's clock. The cost is the server's estimate; nothing here adds it up.
 */

const MINUTE_MS = 60_000;

/** The provider as a person says it (the same words as the server section's). */
const PROVIDER: Record<ServerProvider, string> = { digitalocean: 'DigitalOcean', aws: 'AWS' };
const providerName = (provider: ServerProvider): string => PROVIDER[provider];

/** "just now", "42 min", "3 h 12 min": the whole minutes from `from` to `to`. */
export function durationText(from: string, to: string): string {
  const minutes = Math.max(0, Math.floor((Date.parse(to) - Date.parse(from)) / MINUTE_MS));
  if (minutes < 1) return 'just now';
  if (minutes < 60) return `${String(minutes)} min`;
  return `${String(Math.floor(minutes / 60))} h ${String(minutes % 60)} min`;
}

/** "$0.43", or `null` below a cent (the sentences then say "Less than $0.01"). */
export function moneyText(dollars: number): string | null {
  return dollars < 0.01 ? null : `$${dollars.toFixed(2)}`;
}

const LESS_THAN_A_CENT = 'Less than $0.01';

/** "About $0.43" or "Less than $0.01". */
const aboutMoney = (dollars: number): string => {
  const money = moneyText(dollars);
  return money === null ? LESS_THAN_A_CENT : `About ${money}`;
};

/** "5 Dec": the day, in the viewer's time zone unless `timeZone` says otherwise. */
export function dayText(iso: string, timeZone?: string): string {
  return new Date(iso).toLocaleDateString('en-GB', {
    day: 'numeric',
    month: 'short',
    ...(timeZone === undefined ? {} : { timeZone }),
  });
}

/** "5 Dec, 09:10". */
export function whenText(iso: string, timeZone?: string): string {
  const time = new Date(iso).toLocaleTimeString('en-GB', {
    hour: '2-digit',
    minute: '2-digit',
    hourCycle: 'h23',
    ...(timeZone === undefined ? {} : { timeZone }),
  });
  return `${dayText(iso, timeZone)}, ${time}`;
}

/** The next free `burst-N`, counting from 1, among the names already used. */
export function nextBurstName(taken: readonly string[]): string {
  let n = 1;
  while (taken.includes(`burst-${String(n)}`)) n += 1;
  return `burst-${String(n)}`;
}

/** A temporary runner that is still there: not destroyed, released or failed. */
export const isLiveBurst = (server: RunnerServer): boolean =>
  server.burst === true &&
  server.state !== 'destroyed' &&
  server.state !== 'released' &&
  server.state !== 'failed';

/** What a temporary server is doing, in the strip's words. */
export type BurstUse =
  | { kind: 'unpaired' }
  | { kind: 'busy'; threads: number }
  | { kind: 'idle'; since: string | null }
  | { kind: 'gone' }
  | { kind: 'destroying' }
  | { kind: 'ended' };

/** Where a temporary server is in its use: not paired yet, busy, idle (since when), or ending. */
export function burstUse(server: RunnerServer): BurstUse {
  switch (server.state) {
    case 'requested':
    case 'creating':
      return { kind: 'unpaired' };
    case 'running': {
      // Paired once the machine's pairing was confirmed; a key rotation marks that first pairing
      // `replaced`, and the server is still paired.
      if (server.pairing?.state !== 'confirmed' && server.pairing?.state !== 'replaced')
        return { kind: 'unpaired' };
      const usage = server.usage;
      const threads = usage?.busy_threads ?? 0;
      return threads > 0
        ? { kind: 'busy', threads }
        : { kind: 'idle', since: usage?.idle_since ?? null };
    }
    case 'gone':
      return { kind: 'gone' };
    case 'destroying':
      return { kind: 'destroying' };
    default:
      return { kind: 'ended' };
  }
}

const threadsText = (n: number): string => `${String(n)} ${n === 1 ? 'thread' : 'threads'}`;

/** The strip's "Use" cell: "Idle for 3 h 12 min", "Busy: 2 threads", "Not paired yet". */
export function usageText(server: RunnerServer): string {
  const use = burstUse(server);
  switch (use.kind) {
    case 'unpaired':
      return 'Not paired yet';
    case 'busy':
      return `Busy: ${threadsText(use.threads)}`;
    case 'idle': {
      const asOf = server.usage?.as_of;
      if (use.since === null || asOf === undefined) return 'Not used yet';
      const text = durationText(use.since, asOf);
      return text === 'just now' ? 'Idle just now' : `Idle for ${text}`;
    }
    case 'gone':
      return 'Deleted outside Wrapt';
    case 'destroying':
      return 'Being removed';
    case 'ended':
      return '–';
  }
}

/** The drawer's use row: "Idle" / "For 3 h 12 min", "Busy" / "2 threads", "Use" / "Not paired yet". */
export function usageRow(server: RunnerServer): [label: string, value: string] | null {
  const use = burstUse(server);
  switch (use.kind) {
    case 'unpaired':
      return ['Use', 'Not paired yet'];
    case 'busy':
      return ['Busy', threadsText(use.threads)];
    case 'idle': {
      const asOf = server.usage?.as_of;
      if (use.since === null || asOf === undefined) return ['Idle', 'Not used yet'];
      const text = durationText(use.since, asOf);
      return ['Idle', text === 'just now' ? 'Just now' : `For ${text}`];
    }
    default:
      return null;
  }
}

const priceOf = (server: RunnerServer, usage: ServerUsage | null | undefined): number | null =>
  usage?.price_hourly ?? server.price_hourly ?? null;

/** The price sentence of a server whose price Wrapt does not know (AWS, or an unknown price). */
const priceElsewhere = (server: RunnerServer): string =>
  `The price is in your ${providerName(server.provider)} account.`;

/** The strip's "Cost" cell: "About $0.43 so far", "Less than $0.01 so far", or where the price is. */
export function costShort(server: RunnerServer): string {
  const usage = server.usage;
  if (priceOf(server, usage) === null) return priceElsewhere(server).replace(/\.$/, '');
  const cost = usage?.cost_so_far;
  if (cost == null) return 'No cost yet';
  return `${aboutMoney(cost)} so far`;
}

/** The drawer's "Cost so far" / "Final cost" row, with its basis, per `cost_state`. */
export function costLong(server: RunnerServer, timeZone?: string): string {
  const usage = server.usage;
  const price = priceOf(server, usage);
  if (price === null) return `${priceElsewhere(server)} Wrapt does not know it.`;
  const cost = usage?.cost_so_far;
  const provider = providerName(server.provider);
  if (cost == null) return `Nothing was created at ${provider}, so there is no cost.`;
  switch (usage?.cost_state) {
    case 'final': {
      const how =
        server.state === 'gone'
          ? 'when it was deleted outside Wrapt'
          : server.destroyed_at
            ? `when it was removed on ${dayText(server.destroyed_at, timeZone)}`
            : 'when it was removed';
      return `Final cost ${aboutMoney(cost).toLowerCase()}, stopped ${how}.`;
    }
    case 'at_least': {
      const money = moneyText(cost) ?? '$0.01';
      const release = server.destroyed_at ? ` on ${whenText(server.destroyed_at, timeZone)}` : '';
      return `At least ${money}, counted up to its release${release}. Charges continue until the server is deleted at ${provider}, and Wrapt cannot see them stop.`;
    }
    default:
      return `${aboutMoney(cost)} so far, an estimate from ${provider}’s listed price of $${String(price)} an hour since ${whenText(server.created_at, timeZone)}`;
  }
}

/** The label of the drawer's cost row: "Final cost" once it stopped, else "Cost so far". */
export const costLabel = (server: RunnerServer): string =>
  server.usage?.cost_state === 'final' ? 'Final cost' : 'Cost so far';
