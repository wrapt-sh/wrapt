import { newIdempotencyKey } from '@wrapt/api-client/query';
import type { RunnerOption } from '@wrapt/api-client/platform';
import { useSyncExternalStore } from 'react';
import { registerClearHook } from '@/shell/sdk';
import { preselectRunner, type RunnerPreselect } from '../runner-state';
import {
  agentUnavailable,
  catalogOf,
  defaultAgentFor,
  modelOptionOf,
  planUnavailable,
  type AgentCatalog,
  type Place,
} from '../model-controls';
import type {
  AgentUnavailable,
  Autonomy,
  CreateThread,
  Effort,
  ImageChannel,
  SandboxSize,
  ThreadAgent,
  ThreadOptions,
} from '../types';

/*
 * The new-thread composer's draft (threads-composer TC3): what the person typed and changed.
 * Every optional field is "not changed" while `undefined`: the body leaves it out and the server's
 * default applies (`NewThreadDialog.tsx:251` did the same). The draft lives in module memory, so it
 * survives navigation for the session; switching the project keeps only the text (mockup `th-prj`).
 */

/** A project of the options; `slug` is what the server sends since PJ5 (the generated type lags). */
export type ProjectOption = ThreadOptions['projects'][number] & { slug?: string };

/** The guest capability a start branch needs (threads-composer E6). */
export const START_FROM_CAPABILITY = 'start_from_v1';

/** Shown on the branch chip when the chosen runner's machines cannot start from a branch (E6). */
export const START_FROM_UNSUPPORTED =
  "This runner's machine image cannot start from a branch; rebuild the thread image.";

export interface NewThreadDraft {
  /** The message as typed; trimmed when sent. */
  text: string;
  /** The linked task; `title` is `null` until the task's own read names it. */
  task: { ref: string; title: string | null } | null;
  agent?: ThreadAgent | undefined;
  model?: string | undefined;
  /** The reasoning effort; `undefined` is the model's default. */
  effort?: Effort | undefined;
  /** Fast mode (only a model with `fast`; never with *Approve for me*). */
  fast?: boolean | undefined;
  autonomy?: Autonomy | undefined;
  /** *Plan first* (TC5): the first turn plans and waits for approval. Off after a send. */
  plan?: boolean | undefined;
  /** A runner name (the *Worktree* option is the runner with `local: true`). */
  runner?: string | undefined;
  size?: SandboxSize | undefined;
  imageChannel?: ImageChannel | undefined;
  keepAwakeHours?: number | undefined;
  /** The branch the new branch starts from; `undefined` is each repo's base branch. */
  baseBranch?: string | undefined;
  /** The skills ticked by hand; `undefined` follows the project's skillset. */
  skills?: string[] | undefined;
}

export type DraftPatch = Partial<NewThreadDraft>;

/** The props every chip and menu of the composer takes. */
export interface DraftProps {
  draft: NewThreadDraft;
  change: (patch: DraftPatch) => void;
  options: ThreadOptions;
  /** The current project's options entry; `undefined` without projects or before it resolves. */
  project: ProjectOption | undefined;
  /** The server's message for this chip's field (a `422` pointer), shown under the chip. */
  error?: string | undefined;
  /** Where the popover opens: above the chip (the composer, default) or below (Home's box). */
  side?: 'top' | 'bottom' | undefined;
  /**
   * A class for the chip's popover, which is portalled out of the box: Home's box passes `lp-pop`
   * so its menus take Home's look (home.css; Home Focus plan D2). The composer passes none.
   */
  popupClassName?: string | undefined;
}

export const emptyDraft = (): NewThreadDraft => ({ text: '', task: null });

/**
 * The draft after a send (mockup `ntSend`): the agent, model, permission, runner, size, image
 * channel and keep-awake just used stay; the text, the task, the start branch and the skills go.
 */
export const nextDraft = (sent: NewThreadDraft): NewThreadDraft => ({
  ...emptyDraft(),
  agent: sent.agent,
  model: sent.model,
  effort: sent.effort,
  fast: sent.fast,
  autonomy: sent.autonomy,
  runner: sent.runner,
  size: sent.size,
  imageChannel: sent.imageChannel,
  keepAwakeHours: sent.keepAwakeHours,
});

/**
 * Where the draft's thread runs (OS5b-1): on this computer when its runner is the host
 * runner, picked or preselected (any runner of kind `host`: the managed one is *Worktree*; PR review
 * M2); anywhere else otherwise.
 */
export const draftPlace = (
  draft: NewThreadDraft,
  options: ThreadOptions,
  project: ProjectOption | undefined,
): Place => (draftRunner(draft, options, project)?.kind === 'host' ? 'host' : 'remote');

/**
 * The agent the thread will run: the one picked, else the first of the server's default, Claude
 * Code, Codex and OpenCode the person can use where the thread runs (plan D4).
 */
export const draftAgent = (
  draft: NewThreadDraft,
  options: ThreadOptions,
  project: ProjectOption | undefined,
): ThreadAgent => draft.agent ?? defaultAgentFor(options, draftPlace(draft, options, project));

/** The models of the draft's agent where the thread runs (the host's own list on *Worktree*). */
export const draftCatalog = (
  draft: NewThreadDraft,
  options: ThreadOptions,
  project: ProjectOption | undefined,
): AgentCatalog | undefined =>
  catalogOf(options, draftAgent(draft, options, project), draftPlace(draft, options, project));

/**
 * Why the person cannot start the draft's thread with its agent where it runs (OS5b-1 D7), or
 * `null`: the chip then reads *Select model*, Send waits and the line above the box says why.
 */
export const draftUnavailable = (
  draft: NewThreadDraft,
  options: ThreadOptions,
  project: ProjectOption | undefined,
): AgentUnavailable | null =>
  agentUnavailable(
    options,
    draftAgent(draft, options, project),
    draftPlace(draft, options, project),
  );

/** The model the thread will run: the one picked when the agent lists it there, else the default. */
export function draftModel(
  draft: NewThreadDraft,
  options: ThreadOptions,
  project: ProjectOption | undefined,
): string {
  const catalog = draftCatalog(draft, options, project);
  return draft.model !== undefined && (catalog?.models ?? []).includes(draft.model)
    ? draft.model
    : (catalog?.default_model ?? '');
}

/** Why *Plan first* is not offered for the draft's model, or `undefined` when it is. */
export const draftPlanBlock = (
  draft: NewThreadDraft,
  options: ThreadOptions,
  project: ProjectOption | undefined,
): string | undefined =>
  planUnavailable(
    options,
    draftAgent(draft, options, project),
    draftModel(draft, options, project),
    draftPlace(draft, options, project),
  );

/** Whether *Plan first* is on and the chosen model offers it (the tag shows, the body sends it). */
export const draftPlan = (
  draft: NewThreadDraft,
  options: ThreadOptions,
  project: ProjectOption | undefined,
): boolean => draft.plan === true && draftPlanBlock(draft, options, project) === undefined;

/** The first message of a task linked with no text. */
export const taskOnlyMessage = (ref: string): string => `Work on [[${ref}]].`;

/** The runner preselected for the project (its default, else the instance's), with its note. */
export const preselected = (
  options: ThreadOptions,
  project: ProjectOption | undefined,
): RunnerPreselect =>
  preselectRunner(options.runners ?? [], project?.default_runner, options.default_runner);

/** The runner the thread will be sent to: the one picked, else the preselected one. */
export function draftRunner(
  draft: NewThreadDraft,
  options: ThreadOptions,
  project: ProjectOption | undefined,
): RunnerOption | undefined {
  const name = draft.runner ?? preselected(options, project).name;
  return name === null ? undefined : (options.runners ?? []).find((r) => r.name === name);
}

/**
 * The capacity line for the runner the thread will be sent to (THR-FR-124): a Codex login is
 * shared only by threads on one worktree runner (ADR-0054, 2026-12-09), so the server answers
 * per runner; without a runner entry, its runner-less answer.
 */
export function draftCapacity(
  draft: NewThreadDraft,
  options: ThreadOptions,
  project: ProjectOption | undefined,
  agent: ThreadAgent,
): NonNullable<RunnerOption['capacity']>[string] | undefined {
  return draftRunner(draft, options, project)?.capacity?.[agent] ?? options.capacity?.[agent];
}

/**
 * The draft's capacity line, as the Threads composer and Home's box show it: the chosen model's own
 * line first (OpenCode runs each vendor's models on that vendor's API key, D3c, and a model on this
 * computer on none, OS5d-1 D3), else the agent's line for the draft's runner.
 */
export function draftPreview(
  draft: NewThreadDraft,
  options: ThreadOptions,
  project: ProjectOption | undefined,
): NonNullable<RunnerOption['capacity']>[string] | undefined {
  const agent = draftAgent(draft, options, project);
  const model = draftModel(draft, options, project);
  return (
    modelOptionOf(options, agent, model, draftPlace(draft, options, project))?.capacity ??
    draftCapacity(draft, options, project, agent)
  );
}

/**
 * Whether the machine chip asks to pick a runner: the server lists runners or names a default, but
 * none is chosen and none could be preselected. The send then waits for a pick (mockup `ntSend`).
 */
export function needsRunner(
  draft: NewThreadDraft,
  options: ThreadOptions,
  project: ProjectOption | undefined,
): boolean {
  const defaultName = (project?.default_runner ?? options.default_runner ?? null)?.name ?? null;
  const listed = (options.runners ?? []).length > 0 || defaultName !== null;
  return listed && draftRunner(draft, options, project) === undefined;
}

/** Shown under the machine chip when a send waits for a runner (mockup "Pick a runner first"). */
export const PICK_RUNNER = 'Pick a runner.';

/**
 * Whether a start branch can be asked for on the draft's runner: its guests announced
 * `start_from_v1`. Without a runner list (the server resolves the default) it can.
 */
export function canStartFromBranch(
  draft: NewThreadDraft,
  options: ThreadOptions,
  project: ProjectOption | undefined,
): boolean {
  const runner = draftRunner(draft, options, project);
  if (runner === undefined) return true;
  return (runner.guest_capabilities ?? []).includes(START_FROM_CAPABILITY);
}

/** The skills the thread gets: the ones ticked, else the project's skillset. */
export const draftSkills = (draft: NewThreadDraft, project: ProjectOption | undefined): string[] =>
  draft.skills ?? project?.skills ?? [];

/** Whether the draft can be sent: text, or a linked task (D2). */
export const canSend = (draft: NewThreadDraft, tasksOn: boolean): boolean =>
  draft.text.trim() !== '' || (tasksOn && draft.task !== null);

/**
 * The `POST /threads` body: the message (or D2's text for a task alone) and only what the person
 * changed. `null` when there is nothing to send.
 */
export function createBody(
  draft: NewThreadDraft,
  context: {
    options: ThreadOptions;
    project: ProjectOption | undefined;
    /** The current project's slug, sent as `project`. */
    projectSlug: string | undefined;
    /** Tasks is enabled: a task is linked and sent only then (PL7). */
    tasksOn: boolean;
  },
): CreateThread | null {
  const { options, project, projectSlug, tasksOn } = context;
  if (!canSend(draft, tasksOn)) return null;
  const text = draft.text.trim();
  const task = tasksOn ? draft.task : null;
  const agent = draftAgent(draft, options, project);
  const place = draftPlace(draft, options, project);
  const agentOption = options.agents.find((a) => a.agent === agent);
  const catalog = catalogOf(options, agent, place);
  const modelId =
    draft.model !== undefined && (catalog?.models ?? []).includes(draft.model)
      ? draft.model
      : undefined;
  const modelOption = modelOptionOf(options, agent, modelId ?? catalog?.default_model ?? '', place);
  const autonomy =
    draft.autonomy !== undefined && (agentOption?.autonomy ?? []).includes(draft.autonomy)
      ? draft.autonomy
      : undefined;
  const effort =
    draft.effort !== undefined && (modelOption?.efforts ?? []).includes(draft.effort)
      ? draft.effort
      : undefined;
  // Fast mode and *Approve for me* exclude each other (the server answers 422).
  const fast = draft.fast === true && modelOption?.fast === true && autonomy !== 'auto';
  const projectSkills = project?.skills ?? [];
  const skills = draft.skills;
  const skillsChanged =
    skills !== undefined &&
    (skills.length !== projectSkills.length || skills.some((n, i) => projectSkills[i] !== n));
  const runnerDefault = preselected(options, project).name;
  // A worktree (the local runner) has no image channel and is not kept awake (mockup `machinePop`).
  const remote = place === 'remote';
  return {
    // Text typed wins; a task alone sends D2's sentence, titled after the task (Revision 4).
    message: text !== '' ? text : taskOnlyMessage(task?.ref ?? ''),
    ...(text === '' && task?.title ? { title: task.title } : {}),
    ...(task ? { task: task.ref } : {}),
    ...(projectSlug !== undefined ? { project: projectSlug } : {}),
    // The server's default is for a remote runner: whenever this thread's differs, it is named.
    ...(agent !== options.default_agent ? { agent } : {}),
    ...(modelId !== undefined ? { model: modelId } : {}),
    ...(effort !== undefined ? { effort } : {}),
    ...(fast ? { fast } : {}),
    ...(draftPlan(draft, options, project) ? { plan_first: true } : {}),
    ...(autonomy !== undefined ? { autonomy } : {}),
    ...(draft.runner !== undefined && draft.runner !== runnerDefault
      ? { runner: draft.runner }
      : {}),
    ...(draft.size !== undefined ? { size: draft.size } : {}),
    ...(remote && draft.imageChannel !== undefined ? { image_channel: draft.imageChannel } : {}),
    ...(remote && draft.keepAwakeHours !== undefined
      ? { keep_awake_hours: draft.keepAwakeHours }
      : {}),
    ...(draft.baseBranch !== undefined ? { base_branch: draft.baseBranch } : {}),
    ...(skillsChanged ? { skills } : {}),
  };
}

// ---- Home's Start a thread (plan E16) ------------------------------------------------------------

/** What Home's box holds for a thread: the text, the first task pill, and the other pills. */
export interface HomeBox {
  text: string;
  task: { ref: string; title: string | null } | null;
  context: readonly string[];
}

/**
 * The picks Home starts from (plan E16): the shared draft's sticky ones, which a send writes back
 * (agent and model, effort, fast mode, runner and size). Never the permission, which starts at the
 * server's default every time Home opens, and nothing Home does not show.
 */
export const homePicks = (draft: NewThreadDraft): NewThreadDraft => ({
  ...emptyDraft(),
  agent: draft.agent,
  model: draft.model,
  effort: draft.effort,
  fast: draft.fast,
  runner: draft.runner,
  size: draft.size,
});

/** The sticky picks of `picks`, to write back to the shared draft after a send from Home. */
export const stickyPicks = (picks: NewThreadDraft): DraftPatch => ({
  agent: picks.agent,
  model: picks.model,
  effort: picks.effort,
  fast: picks.fast,
  runner: picks.runner,
  size: picks.size,
});

/**
 * The `POST /threads` body of Home's *Start a thread* (plan E16): the message (or D2's sentence for
 * a task alone), `task`, `context`, and only what Home shows: the model chip (agent, model, effort,
 * fast mode), the machine chip (runner, size) and the permission. *Plan first*, the start branch,
 * skills, the image channel and keep-awake are never sent, so their server defaults apply.
 * `createBody` is unchanged. `null` when there is nothing to send.
 */
export function homeBody(
  picks: NewThreadDraft,
  box: HomeBox,
  context: {
    options: ThreadOptions;
    project: ProjectOption | undefined;
    projectSlug: string | undefined;
  },
): CreateThread | null {
  const shown: NewThreadDraft = {
    text: box.text,
    task: box.task,
    agent: picks.agent,
    model: picks.model,
    effort: picks.effort,
    fast: picks.fast,
    autonomy: picks.autonomy,
    runner: picks.runner,
    size: picks.size,
  };
  // The box already left a task out while Tasks is off (its pill is context then).
  const body = createBody(shown, { ...context, tasksOn: true });
  if (body === null) return null;
  return box.context.length > 0 ? { ...body, context: [...box.context] } : body;
}

// ---- The session store --------------------------------------------------------------------------

interface Stored {
  draft: NewThreadDraft;
  /** The project the draft's choices were made in; another project keeps only the text. */
  project: string | undefined;
  /** One idempotency key per payload: a double send reuses it, an edited payload gets a new one. */
  attempt: { key: string; payload: string } | null;
}

let stored: Stored = { draft: emptyDraft(), project: undefined, attempt: null };
const listeners = new Set<() => void>();

function set(next: Stored): void {
  stored = next;
  for (const listener of listeners) listener();
}

const subscribe = (listener: () => void): (() => void) => {
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
  };
};

/** The draft for `projectSlug`: another project's draft keeps only its text. */
function draftFor(projectSlug: string | undefined): NewThreadDraft {
  if (stored.project === projectSlug) return stored.draft;
  return { ...emptyDraft(), text: stored.draft.text };
}

/**
 * The composer's draft for the current project, and its setters. `reset` starts the next draft
 * after a send: the choices just used stay, the rest goes (`nextDraft`).
 */
export function useNewThreadDraft(projectSlug: string | undefined): {
  draft: NewThreadDraft;
  change: (patch: DraftPatch) => void;
  /** Puts `next` in place of the draft: nothing of the current one survives (`?from=`). */
  replace: (next: NewThreadDraft) => void;
  reset: () => void;
} {
  const snapshot = useSyncExternalStore(subscribe, () => stored);
  const draft = snapshot.project === projectSlug ? snapshot.draft : draftFor(projectSlug);
  return {
    draft,
    change: (patch) => {
      set({
        draft: { ...draftFor(projectSlug), ...patch },
        project: projectSlug,
        attempt: stored.attempt,
      });
    },
    replace: (next) => {
      set({ draft: next, project: projectSlug, attempt: stored.attempt });
    },
    reset: () => {
      set({ draft: nextDraft(draftFor(projectSlug)), project: projectSlug, attempt: null });
    },
  };
}

/** The idempotency key for `body`: the same payload keeps its key, a changed one gets a new key. */
export function attemptKey(body: CreateThread): string {
  const payload = JSON.stringify(body);
  if (stored.attempt?.payload === payload) return stored.attempt.key;
  const key = newIdempotencyKey();
  stored = { ...stored, attempt: { key, payload } };
  return key;
}

/**
 * Forgets the stored attempt after a refusal the server stored for its key (ADR-0004): the same key
 * would only replay that refusal, so the next send gets a new key.
 */
export function forgetAttempt(): void {
  stored = { ...stored, attempt: null };
}

/** Test hook: forget the draft (each test starts from an empty composer). */
export function resetNewThreadDraft(): void {
  set({ draft: emptyDraft(), project: undefined, attempt: null });
}

// A draft is the person's own words: sign-out, a 401 or a change of user empties it.
registerClearHook(resetNewThreadDraft);
