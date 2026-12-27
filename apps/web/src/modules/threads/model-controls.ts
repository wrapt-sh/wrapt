import { agentName } from './format';
import type {
  AgentUnavailable,
  Autonomy,
  Effort,
  ModelOption,
  Thread,
  ThreadAgent,
  ThreadOptions,
} from './types';

/*
 * Model, reasoning effort, fast mode and permission labels (threads-composer TC4, ADR-0052
 * amendment 2026-12-04). The options' `model_options` say what each model offers; these helpers
 * name it the way the mockup does (`TH_MODELS`, `EFFORT_LABEL`, `TH_PERMS`).
 *
 * OS5b-1 (ADR-0118 amendment 2026-12-10): each agent lists its own models, in one catalog per
 * place a thread runs. `remote` is the thread image's (the top-level `model_options`); `host` is
 * the listing of the agent's CLI on this computer (`AgentOption.host`), for threads on the host
 * runner, used once it listed something. Every model question goes through `catalogOf`.
 */

/** Where a thread runs, for its catalog: on this computer (the host runner) or anywhere else. */
export type Place = 'host' | 'remote';

/** The models of an agent in one place: what the chip, the efforts and the body check against. */
export interface AgentCatalog {
  default_model: string;
  models: string[];
  model_options: ModelOption[];
}

/**
 * The catalog of `agent` for `place`: this computer's own listing on the host runner when it has
 * listed models, else the thread image's.
 */
export function catalogOf(
  options: ThreadOptions | undefined,
  agent: ThreadAgent,
  place: Place = 'remote',
): AgentCatalog | undefined {
  const option = options?.agents.find((a) => a.agent === agent);
  if (!option) return undefined;
  const host = place === 'host' ? option.host : null;
  if (host && host.model_options.length > 0)
    return {
      default_model: host.default_model,
      models: host.models,
      model_options: host.model_options,
    };
  return {
    default_model: option.default_model,
    models: option.models,
    model_options: option.model_options ?? [],
  };
}

/** The place of a started thread: its runner's kind (`Thread.runner.kind`, OS5b-1 D8). */
export const threadPlace = (thread: Pick<Thread, 'runner'>): Place =>
  thread.runner?.kind === 'host' ? 'host' : 'remote';

/**
 * Why the viewer cannot start a thread with `agent` in `place` (OS5b-1 D3), or `null`. On the host
 * runner `host` is the whole answer once this computer listed the agent (OS5d-1 D6): OpenCode with a
 * local model needs no key there. `unavailable` holds everywhere else.
 */
export function agentUnavailable(
  options: ThreadOptions,
  agent: ThreadAgent,
  place: Place,
): AgentUnavailable | null {
  const option = options.agents.find((a) => a.agent === agent);
  if (!option) return null;
  const answer = place === 'host' && option.host ? option.host : option;
  return answer.unavailable ?? null;
}

/** The candidates for a new thread's agent after the server's default (plan D4). */
const DEFAULT_ORDER: readonly ThreadAgent[] = ['claude', 'codex', 'opencode'];

/**
 * The agents in their fixed order (Claude Code, Codex, OpenCode, then any other), for screens about
 * existing threads such as the list filter. The options list usable agents first (OS5b-1), which
 * only the new-thread picker follows.
 */
export function inFixedOrder<T extends { agent: ThreadAgent }>(agents: readonly T[]): T[] {
  const rank = (agent: ThreadAgent): number => {
    const i = DEFAULT_ORDER.indexOf(agent);
    return i === -1 ? DEFAULT_ORDER.length : i;
  };
  return [...agents].sort((a, b) => rank(a.agent) - rank(b.agent));
}

/**
 * The agent a new thread in `place` gets when the person picked none (plan D4): the first of the
 * server's default, Claude Code, Codex and OpenCode the viewer can use there; else the server's
 * default (the picker then says why).
 */
export function defaultAgentFor(options: ThreadOptions, place: Place): ThreadAgent {
  const candidates = [options.default_agent, ...DEFAULT_ORDER];
  return (
    candidates.find(
      (agent) =>
        options.agents.some((a) => a.agent === agent) &&
        agentUnavailable(options, agent, place) === null,
    ) ?? options.default_agent
  );
}

/** The effort labels, lowest first (mockup `TH_EFFORT`). */
export const EFFORT_LABEL: Record<Effort, string> = {
  low: 'Low',
  medium: 'Medium',
  high: 'High',
  xhigh: 'Extra high',
  max: 'Max',
};

/** The permission modes' labels (mockup `TH_PERMS`). */
export const AUTONOMY_LABEL: Record<Autonomy, string> = {
  autonomous: 'Full access',
  auto: 'Approve for me',
  ask: 'Ask first',
};

/** Why fast mode and *Approve for me* exclude each other (Claude Code turns `auto` off with fast). */
export const FAST_EXCLUDES_AUTO = 'Not with fast mode';
export const AUTO_EXCLUDES_FAST = 'Not with Approve for me';

/** Shown where a running thread's machine image predates model controls (`409 guest_outdated`). */
export const GUEST_OUTDATED = 'Restart the thread on a newer machine image to use this.';

/**
 * Why *Plan first* is not offered for this agent and model (threads-composer TC5), or `undefined`
 * when it is: the catalog must list the model with `plan_mode` (Claude yes, Codex no). Plan mode is
 * the agent's (OS5b-1 D5), so a model the agent no longer lists keeps what its other models have.
 */
export function planUnavailable(
  options: ThreadOptions | undefined,
  agent: ThreadAgent,
  id: string,
  place: Place = 'remote',
): string | undefined {
  // Unknown options (loading or failed) disable nothing: the server still refuses `422 /plan`.
  if (options === undefined) return undefined;
  const model = modelOptionOf(options, agent, id, place);
  const offered = model
    ? model.plan_mode
    : (catalogOf(options, agent, place)?.model_options ?? []).some((m) => m.plan_mode);
  if (offered) return undefined;
  const label = options.agents.find((a) => a.agent === agent)?.label;
  return `Not available for ${label ?? agentName(agent)}`;
}

/** The agent's model `id` from the catalog of `place`, if it lists it. */
export function modelOptionOf(
  options: ThreadOptions | undefined,
  agent: ThreadAgent,
  id: string,
  place: Place = 'remote',
): ModelOption | undefined {
  return catalogOf(options, agent, place)?.model_options.find((m) => m.id === id);
}

/** The model's name as people read it ("Opus 5.5"), or its id when the catalog does not list it. */
export function modelLabel(
  options: ThreadOptions | undefined,
  agent: ThreadAgent,
  id: string,
  place: Place = 'remote',
): string {
  return modelOptionOf(options, agent, id, place)?.label ?? id;
}

/** OpenCode's providers that are a model server on the computer Wrapt runs on (OS5d-1 D3). */
const LOCAL_PROVIDERS: ReadonlySet<string> = new Set(['ollama']);

/** Whether a model runs on this computer's own model server and needs no account. */
export const isLocalModel = (agent: ThreadAgent, id: string): boolean =>
  agent === 'opencode' && LOCAL_PROVIDERS.has(id.slice(0, Math.max(0, id.indexOf('/'))));

/** Shown beside a started thread's model that its agent no longer lists (OS5b-1 D7). */
export const NO_LONGER_LISTED = 'No longer listed';

/** The effort that applies: the chosen one, else the model's default (`null` on the wire). */
export function effectiveEffort(
  model: ModelOption | undefined,
  effort: Effort | null | undefined,
): Effort | undefined {
  return effort ?? model?.default_effort ?? undefined;
}

/**
 * The thread's model as the Info panel and the chips write it: "Opus 5.5 · High · Fast". The
 * effort is left out when neither the thread nor the options name one.
 */
export function modelSummary(
  options: ThreadOptions | undefined,
  agent: ThreadAgent,
  id: string,
  effort: Effort | null | undefined,
  fast: boolean | undefined,
  place: Place = 'remote',
): string {
  const model = modelOptionOf(options, agent, id, place);
  const level = effectiveEffort(model, effort);
  return [model?.label ?? id, level ? EFFORT_LABEL[level] : null, fast ? 'Fast' : null]
    .filter((part): part is string => part !== null)
    .join(' · ');
}
