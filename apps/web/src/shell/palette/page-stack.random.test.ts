import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import type { Command, CommandContext } from '../sdk/manifest';
import { createPageStack } from './page-stack';

/**
 * A randomized invariant test for the page stack (seeded, no dependency). A small universe of
 * commands (4 levels, ids like `1b`) changes at random while pages are pushed, popped, refreshed,
 * retried and resolved and while loads settle in random order. After every step the invariants of
 * page-stack.ts are checked against a model that knows the live definitions.
 */

const RUNS = Number(process.env.PAGE_STACK_RUNS ?? 300);
const STEPS = Number(process.env.PAGE_STACK_STEPS ?? 40);
const ctx: CommandContext = {
  route: '/',
  refsInView: [],
  selection: [],
  user: { id: 'u', role: 'admin' },
};

function mulberry32(seed: number): () => number {
  let a = seed;
  return () => {
    a = (a + 0x6d2b79f5) | 0;
    let t = Math.imul(a ^ (a >>> 15), 1 | a);
    t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}

type Mode = 'array' | 'resolve' | 'reject' | 'throw' | 'absent';
interface Def {
  when: boolean;
  mode: Mode;
  /** Ids of the next level that are present. */
  kids: Set<string>;
  title: number;
}
const LETTERS = ['a', 'b', 'c'];
const LEVELS = 4;
const idsOf = (level: number) => LETTERS.map((l) => `${String(level)}${l}`);
const levelOf = (id: string) => Number(id[0]);

function must<T>(value: T | undefined): T {
  if (value === undefined) throw new Error('missing value');
  return value;
}

const unhandled: unknown[] = [];
const onUnhandled = (reason: unknown) => {
  unhandled.push(reason);
};
beforeEach(() => {
  unhandled.length = 0;
  process.on('unhandledRejection', onUnhandled);
});
afterEach(() => {
  process.off('unhandledRejection', onUnhandled);
});

const tick = async (n = 6) => {
  for (let i = 0; i < n; i++) await Promise.resolve();
};

type Tagged = readonly Command[] & { serial?: number };

async function runOnce(seed: number) {
  const rand = mulberry32(seed);
  const pick = <T>(list: readonly T[]): T => must(list[Math.floor(rand() * list.length)]);
  const chance = (p: number) => rand() < p;

  const defs = new Map<string, Def>();
  for (let level = 0; level < LEVELS; level++) {
    for (const id of idsOf(level)) {
      defs.set(id, {
        when: true,
        mode:
          level === LEVELS - 1
            ? 'absent'
            : pick<Mode>(['array', 'array', 'resolve', 'reject', 'throw']),
        kids: new Set(level === LEVELS - 1 ? [] : idsOf(level + 1).filter(() => chance(0.7))),
        title: 0,
      });
    }
  }
  const rootIds = new Set(idsOf(0));
  const defOf = (id: string): Def => must(defs.get(id));

  let serial = 0;
  const pending: { settle: () => void; fail: () => void; done: boolean }[] = [];
  const calls: { id: string; serial: number }[] = [];
  let allowed = false;
  const violations: string[] = [];
  const applied: string[] = [];

  const makeList = (id: string, n: number): Tagged => {
    const def = defOf(id);
    const list: Command[] = [...def.kids].sort().map((kid) => make(kid));
    return Object.assign(list, { serial: n });
  };
  function make(id: string): Command {
    const def = defOf(id);
    const base: Command = {
      id,
      title: `${id}-${String(def.title)}`,
      when: () => defOf(id).when,
    };
    if (def.mode === 'absent') return { ...base, run: () => undefined };
    return {
      ...base,
      children: () => {
        if (!allowed) violations.push(`children(${id}) called outside push/refresh/retry`);
        const n = ++serial;
        calls.push({ id, serial: n });
        const mode = defOf(id).mode;
        if (mode === 'throw') throw new Error(`throw ${id}`);
        if (mode === 'array') return makeList(id, n);
        const items = makeList(id, n);
        return new Promise<readonly Command[]>((resolve, reject) => {
          const entry = {
            done: false,
            settle: () => {
              entry.done = true;
              if (mode === 'reject') reject(new Error(`reject ${id}`));
              else resolve(items);
            },
            fail: () => {
              entry.done = true;
              reject(new Error(`reject ${id}`));
            },
          };
          pending.push(entry);
        });
      },
    };
  }
  const liveRoots = (): Command[] => [...rootIds].sort().map((id) => make(id));

  const stack = createPageStack({
    roots: liveRoots,
    ctx: () => ctx,
    offered: (c) => (c.when ? c.when(ctx) : true),
    onChange: () => undefined,
    onUnavailable: () => undefined,
  });
  const guard = <T>(fn: () => T): T => {
    allowed = true;
    try {
      return fn();
    } finally {
      allowed = false;
    }
  };

  const births = new Map<number, number>();
  const seen = new Set<number>();

  /** Whether `id` is listed under its parent in the live definitions (array levels only). */
  const liveListed = (parentId: string | undefined, id: string): boolean => {
    if (parentId === undefined) return rootIds.has(id);
    const parent = defOf(parentId);
    return parent.mode !== 'array' || parent.kids.has(id);
  };

  const checkInvariants = (label: string) => {
    const pages = stack.pages();
    expect(violations, label).toEqual([]);
    pages.forEach((page, i) => {
      expect(page.path.length, label).toBe(i + 1);
      if (i > 0) expect(page.path.slice(0, i), label).toEqual(must(pages[i - 1]).path);
      // Whatever sits above a stale page is stale too (its level below may still change it).
      if (page.stale) {
        expect(
          pages.slice(i + 1).every((above) => above.stale),
          `${label}: a page above stale ${page.path.join('/')} is not stale`,
        ).toBe(true);
      }
      if (!seen.has(page.key)) {
        seen.add(page.key);
        births.set(page.key, births.get(page.key) ?? 0);
      }
      // (b) the applied list is the latest load of this page's life, or an older one while stale.
      if (page.state.status === 'ready') {
        const tag = (page.state.items as Tagged).serial ?? -1;
        const id = must(page.path[i]);
        const mine = calls.filter((c) => c.id === id && c.serial > must(births.get(page.key)));
        expect(mine.length, `${label}: ready page ${id} was loaded`).toBeGreaterThan(0);
        const latest = must(mine.at(-1)).serial;
        expect(tag, `${label}: tag of ${id}`).toBeGreaterThan(must(births.get(page.key)));
        expect(tag, `${label}: tag of ${id}`).toBeLessThanOrEqual(latest);
        if (!page.stale) expect(tag, `${label}: ${id} shows the latest load`).toBe(latest);
        applied.push(`${String(page.key)}:${String(tag)}`);
      }
    });
  };

  const checkResolve = (id: string, label: string) => {
    guard(() => {
      stack.refresh(true); // what the palette does before every activation
    });
    const result = stack.resolve(id);
    const pages = stack.pages();
    if (!result.ok) return;
    // (a) reachable from the live roots through the current path, everything ready and offered.
    let parentId: string | undefined;
    pages.forEach((page, i) => {
      const ancestor = must(page.path[i]);
      expect(
        liveListed(parentId, ancestor),
        `${label}: ${ancestor} listed under ${parentId ?? 'the roots'}`,
      ).toBe(true);
      const def = defOf(ancestor);
      expect(def.when, `${label}: ancestor ${ancestor} offered`).toBe(true);
      expect(def.mode, `${label}: ancestor ${ancestor} has children`).not.toBe('absent');
      expect(page.state.status, `${label}: page ${ancestor}`).toBe('ready');
      expect(page.stale, `${label}: page ${ancestor} stale`).toBe(false);
      parentId = ancestor;
    });
    expect(liveListed(parentId, id), `${label}: leaf ${id} listed`).toBe(true);
    expect(defOf(id).when, `${label}: leaf offered`).toBe(true);
    expect(result.command.id).toBe(id);
    const top = pages.at(-1);
    if (top?.state.status === 'ready') {
      expect(top.state.items.includes(result.command), `${label}: latest items`).toBe(true);
    }
  };

  const topIds = (): string[] => {
    const top = stack.pages().at(-1);
    if (!top) return [...rootIds];
    return top.state.status === 'ready' ? top.state.items.map((c) => c.id) : [];
  };

  for (let step = 0; step < STEPS; step++) {
    const op = pick([
      'push',
      'push',
      'push',
      'pop',
      'mutate',
      'mutate',
      'refresh',
      'settle',
      'settle',
      'retry',
      'resolve',
      'rerender',
    ]);
    const label = `seed ${String(seed)} step ${String(step)} ${op}`;
    switch (op) {
      case 'push': {
        const ids = topIds();
        const id = ids.length > 0 && chance(0.9) ? pick(ids) : pick([...defs.keys()]);
        const before = serial;
        const r = guard(() => stack.push(id, 'q', null));
        if (r.ok) {
          const top = must(stack.pages().at(-1));
          births.set(top.key, before);
          expect(top.path.at(-1)).toBe(id);
        }
        break;
      }
      case 'pop':
        stack.pop();
        break;
      case 'mutate': {
        const id = pick([...defs.keys()]);
        const def = defOf(id);
        const level = levelOf(id);
        const what = pick(['when', 'mode', 'kid', 'root', 'title']);
        if (what === 'when') def.when = !def.when;
        else if (what === 'title') def.title += 1;
        else if (what === 'mode' && level < LEVELS - 1) {
          def.mode = pick<Mode>(['array', 'resolve', 'reject', 'throw', 'absent']);
        } else if (what === 'kid' && level < LEVELS - 1) {
          const kid = pick(idsOf(level + 1));
          if (def.kids.has(kid)) def.kids.delete(kid);
          else def.kids.add(kid);
        } else if (what === 'root') {
          const root = pick(idsOf(0));
          if (rootIds.has(root)) rootIds.delete(root);
          else rootIds.add(root);
        }
        if (chance(0.7)) {
          guard(() => {
            stack.refresh(chance(0.5));
          });
        }
        break;
      }
      case 'refresh':
        guard(() => {
          stack.refresh(chance(0.5));
        });
        break;
      case 'rerender': {
        // A host re-renders and a loader on the open path switches between array and promise.
        const open = stack.pages().map((p) => must(p.path.at(-1)));
        const id = open.length > 0 ? pick(open) : pick([...defs.keys()]);
        const def = defOf(id);
        // Only array to promise: a level that last returned a promise is not called again by a
        // host re-render, so it cannot notice that its loader became synchronous.
        if (def.mode === 'array') def.mode = 'resolve';
        guard(() => {
          stack.refresh(true);
        });
        break;
      }
      case 'settle': {
        const open = pending.filter((p) => !p.done);
        // The rest of an earlier refresh or retry continues when a load settles.
        allowed = true;
        if (open.length > 0) pick(open).settle();
        await tick();
        allowed = false;
        break;
      }
      case 'retry':
        guard(() => {
          stack.retry(stack.pages().at(-1)?.key ?? -1);
        });
        break;
      case 'resolve':
        checkResolve(pick([...defs.keys()]), label);
        break;
    }
    checkInvariants(label);
  }

  // Liveness: once every load settles, nothing stays stale or loading.
  for (let round = 0; round < 12; round++) {
    const open = pending.filter((p) => !p.done);
    if (open.length === 0) break;
    allowed = true;
    for (const entry of open.sort(() => rand() - 0.5)) entry.settle();
    await tick();
    allowed = false;
  }
  await tick();
  checkInvariants(`seed ${String(seed)} end`);
  for (const page of stack.pages()) {
    expect(page.stale, `seed ${String(seed)} end: ${page.path.join('/')} stuck stale`).toBe(false);
    expect(
      page.state.status,
      `seed ${String(seed)} end: ${page.path.join('/')} stuck loading`,
    ).not.toBe('loading');
  }
  stack.dispose();
  // Late results of disposed pages must not apply anywhere.
  for (const entry of pending.filter((p) => !p.done)) entry.settle();
  await tick();
  expect(stack.pages()).toEqual([]);
}

describe('page stack, randomized', () => {
  it(`keeps its invariants over ${String(RUNS)} runs of ${String(STEPS)} steps`, async () => {
    for (let seed = 1; seed <= RUNS; seed++) await runOnce(seed);
    await new Promise((resolve) => setTimeout(resolve, 10));
    // (c) no promise was left without a rejection handler.
    expect(unhandled).toEqual([]);
  }, 60_000);
});
