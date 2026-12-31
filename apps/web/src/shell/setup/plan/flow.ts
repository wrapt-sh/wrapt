import { PLUGIN_GROUPS } from './catalog';
import type { ScreenId, SetupPlan, SetupProgress, Use } from './plan';

/** What the order of the screens depends on besides the answers (plan D3). */
export interface FlowContext {
  /** The server proved that this request comes from the computer it runs on. */
  local: boolean;
  /** The page's address is a loopback one. */
  loopback: boolean;
  /** The visitor still has to enter the setup code. */
  code: boolean;
  /** A signed-in admin whose setup was interrupted; `null` for a new Wrapt. */
  resumed: {
    /** The use the server recorded, or `null` when it recorded none. */
    use: Use | null;
    /** Agents already work in folders on this computer. */
    foldersOn: boolean;
  } | null;
  /** The desktop app asks: it sets Wrapt up on its own computer only, until OV6d. */
  app?: boolean;
}

/** "Just me, on this computer" needs the computer Wrapt runs on. */
export const canChooseSolo = (context: FlowContext): boolean => context.local;

/**
 * Whether this Wrapt answers only on the computer it runs on. Only then does "always on" or "My
 * team" have to be set up elsewhere (ADR-0130 section 2). A forwarded port has a loopback address
 * but is not proven local, so it stays a server, and every use keeps a way on.
 */
const onlyHere = (context: FlowContext): boolean =>
  context.app === true || (context.local && context.loopback);

/** The question about plugins, while there is a plugin to offer. */
const PLUGINS: readonly ScreenId[] = PLUGIN_GROUPS.length > 0 ? ['plugins'] : [];

/** The screens of one path, in order; the dots under the buttons show them. */
export function setupFlow(path: 'new' | 'join', plan: SetupPlan, context: FlowContext): ScreenId[] {
  if (path === 'join') return ['start', 'join'];
  const end: ScreenId[] = ['setup', 'project', 'done'];
  const { resumed } = context;
  const alone = plan.use === 'solo' || plan.use === null;
  const people: ScreenId[] = plan.use === 'team' ? ['people'] : [];
  if (resumed !== null) {
    // Without a recorded use the card asks for it, and the folders sentence stands on that card.
    const first: ScreenId[] =
      resumed.use === null
        ? ['use']
        : resumed.use === 'solo' && !resumed.foldersOn
          ? ['agents']
          : [];
    return [...first, ...PLUGINS, 'ai', ...(alone ? [] : [...people, 'review' as const]), ...end];
  }
  const start: ScreenId[] = context.code ? ['start', 'code', 'use'] : ['start', 'use'];
  if (alone) return [...start, ...PLUGINS, 'ai', ...end];
  if (onlyHere(context)) return [...start, 'elsewhere'];
  return [...start, ...PLUGINS, 'ai', 'account', ...people, 'review', ...end];
}

/** The screens that come after "Set up Wrapt": there is no way back into the questions. */
const AFTER: ReadonlySet<ScreenId> = new Set<ScreenId>(['setup', 'project', 'done']);

export function nextScreen(flow: readonly ScreenId[], screen: ScreenId): ScreenId | null {
  const at = flow.indexOf(screen);
  return at === -1 ? null : (flow[at + 1] ?? null);
}

export function previousScreen(flow: readonly ScreenId[], screen: ScreenId): ScreenId | null {
  const at = flow.indexOf(screen);
  return at <= 0 || AFTER.has(screen) ? null : (flow[at - 1] ?? null);
}

/**
 * Which question a reloaded page goes on with. Secrets were not kept, so it goes back to the
 * first screen that has to ask for one again: the setup code, the pasted logins, or the password.
 */
export function screenAfterReload(
  flow: readonly ScreenId[],
  progress: Pick<SetupProgress, 'screen' | 'plan' | 'pasted'>,
): ScreenId {
  const { plan, pasted } = progress;
  const questions = flow.filter((id) => !AFTER.has(id));
  // The setup had begun: its last question, from which "Set up Wrapt" starts it again.
  const screen = AFTER.has(progress.screen) ? (questions.at(-1) ?? 'start') : progress.screen;
  const at = flow.indexOf(screen);
  if (at === -1) return flow[0] ?? 'start';
  const again = flow.find(
    (id) =>
      id === 'code' ||
      (id === 'ai' && pasted.length > 0) ||
      (id === 'account' && plan.account?.viaProvider !== true),
  );
  return again !== undefined && flow.indexOf(again) < at ? again : screen;
}
