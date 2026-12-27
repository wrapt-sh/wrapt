import { describe, expect, it } from 'vitest';
import {
  canStartFromBranch,
  createBody,
  draftAgent,
  draftCapacity,
  draftModel,
  draftUnavailable,
  emptyDraft,
  homeBody,
  homePicks,
  nextDraft,
  stickyPicks,
  type NewThreadDraft,
  type ProjectOption,
} from './draft';
import type { ThreadOptions } from '../types';

const runner = (name: string, capabilities: string[], local = false) => ({
  name,
  kind: local ? 'host' : 'docker',
  state: 'online' as const,
  running: 0,
  max_running: 4,
  local,
  guest_capabilities: capabilities,
});

const options = {
  agents: [
    {
      agent: 'claude',
      label: 'Claude Code',
      models: ['claude-default', 'claude-big'],
      model_options: [
        {
          id: 'claude-default',
          label: 'Default',
          efforts: ['low', 'high'],
          default_effort: 'high',
          fast: false,
        },
        {
          id: 'claude-big',
          label: 'Big',
          efforts: ['low', 'high', 'max'],
          default_effort: 'high',
          fast: true,
        },
      ],
      default_model: 'claude-default',
      autonomy: ['autonomous', 'ask', 'auto'],
    },
    {
      agent: 'codex',
      label: 'Codex',
      models: ['codex-default'],
      default_model: 'codex-default',
      autonomy: ['autonomous'],
    },
  ],
  default_agent: 'claude',
  image_channels: ['stable', 'canary'],
  sizes: [],
  projects: [],
  runners: [runner('lab', ['start_from_v1']), runner('old', []), runner('managed-local', [], true)],
  default_runner: { name: 'lab', allowed: true, state: 'online' },
} as unknown as ThreadOptions;

const project = { slug: 'app', skills: ['triage'] } as unknown as ProjectOption;
const context = { options, project, projectSlug: 'app', tasksOn: true };
const draft = (patch: Partial<NewThreadDraft>): NewThreadDraft => ({ ...emptyDraft(), ...patch });

describe('the new-thread body (threads-composer TC3)', () => {
  it('sends the message and the project, and nothing the person did not change', () => {
    expect(createBody(draft({ text: '  Fix the login redirect.  ' }), context)).toEqual({
      message: 'Fix the login redirect.',
      project: 'app',
    });
  });

  it('nothing to send without text or a task', () => {
    expect(createBody(draft({ text: '  ' }), context)).toBeNull();
  });

  it("a task with no text sends D2's sentence with the task's title", () => {
    const task = { ref: 'T-1', title: 'Fix login redirect' };
    expect(createBody(draft({ task }), context)).toEqual({
      message: 'Work on [[T-1]].',
      title: 'Fix login redirect',
      task: 'T-1',
      project: 'app',
    });
  });

  it('typed text with a task sends the text and no title', () => {
    const task = { ref: 'T-1', title: 'Fix login redirect' };
    expect(createBody(draft({ text: 'Check cookies', task }), context)).toEqual({
      message: 'Check cookies',
      task: 'T-1',
      project: 'app',
    });
  });

  it('with Tasks off a task is neither sent nor enough to send', () => {
    const off = { ...context, tasksOn: false };
    expect(createBody(draft({ task: { ref: 'T-1', title: 'x' } }), off)).toBeNull();
    expect(createBody(draft({ text: 'Go', task: { ref: 'T-1', title: 'x' } }), off)).toEqual({
      message: 'Go',
      project: 'app',
    });
  });

  it('sends each changed field, and leaves out a default or an unsupported choice', () => {
    expect(
      createBody(
        draft({
          text: 'Go',
          agent: 'claude',
          model: 'claude-big',
          autonomy: 'ask',
          runner: 'old',
          size: '8x32',
          imageChannel: 'canary',
          keepAwakeHours: 4,
          baseBranch: 'release-2',
          skills: ['triage', 'deploy'],
        }),
        context,
      ),
    ).toEqual({
      message: 'Go',
      project: 'app',
      model: 'claude-big',
      autonomy: 'ask',
      runner: 'old',
      size: '8x32',
      image_channel: 'canary',
      keep_awake_hours: 4,
      base_branch: 'release-2',
      skills: ['triage', 'deploy'],
    });
    // Codex has no "ask", the preselected runner is the default, the skills are the project's.
    expect(
      createBody(
        draft({ text: 'Go', agent: 'codex', autonomy: 'ask', runner: 'lab', skills: ['triage'] }),
        context,
      ),
    ).toEqual({ message: 'Go', project: 'app', agent: 'codex' });
  });

  it('sends no image channel or keep awake for a worktree (the local runner)', () => {
    expect(
      createBody(
        draft({ text: 'Go', runner: 'managed-local', imageChannel: 'canary', keepAwakeHours: 4 }),
        context,
      ),
    ).toEqual({ message: 'Go', project: 'app', runner: 'managed-local' });
    // The local runner as the default: nothing is sent for it either.
    const local = {
      ...options,
      default_runner: { name: 'managed-local', allowed: true, state: 'online' },
    } as unknown as ThreadOptions;
    expect(
      createBody(draft({ text: 'Go', imageChannel: 'canary', keepAwakeHours: 4 }), {
        ...context,
        options: local,
      }),
    ).toEqual({ message: 'Go', project: 'app' });
  });

  it('a start branch is possible only where the runner announced start_from_v1', () => {
    expect(canStartFromBranch(draft({}), options, project)).toBe(true);
    expect(canStartFromBranch(draft({ runner: 'old' }), options, project)).toBe(false);
    expect(canStartFromBranch(draft({ runner: 'managed-local' }), options, project)).toBe(false);
    const none = { ...options, runners: [], default_runner: null } as unknown as ThreadOptions;
    expect(canStartFromBranch(draft({}), none, project)).toBe(true);
  });
});

describe('model controls in the body (threads-composer TC4)', () => {
  it('sends the effort and fast mode the chosen model offers', () => {
    expect(
      createBody(draft({ text: 'Go', model: 'claude-big', effort: 'max', fast: true }), context),
    ).toEqual({ message: 'Go', project: 'app', model: 'claude-big', effort: 'max', fast: true });
  });

  it('leaves out an effort or fast mode the model lacks, and fast with Approve for me', () => {
    expect(
      createBody(
        draft({ text: 'Go', model: 'claude-default', effort: 'max', fast: true }),
        context,
      ),
    ).toEqual({ message: 'Go', project: 'app', model: 'claude-default' });
    expect(
      createBody(draft({ text: 'Go', model: 'claude-big', fast: true, autonomy: 'auto' }), context),
    ).toEqual({ message: 'Go', project: 'app', model: 'claude-big', autonomy: 'auto' });
  });

  it('keeps the effort and fast mode for the next draft', () => {
    expect(nextDraft(draft({ text: 'Go', effort: 'high', fast: true }))).toMatchObject({
      effort: 'high',
      fast: true,
    });
  });
});

describe('the next draft (mockup ntSend)', () => {
  it('keeps the agent, model, permission, runner, size, channel and keep awake, and nothing else', () => {
    expect(
      nextDraft(
        draft({
          text: 'Go',
          task: { ref: 'T-1', title: 'Fix login redirect' },
          agent: 'codex',
          model: 'codex-default',
          autonomy: 'autonomous',
          runner: 'old',
          size: '8x32',
          imageChannel: 'canary',
          keepAwakeHours: 4,
          baseBranch: 'release-2',
          skills: ['triage', 'deploy'],
        }),
      ),
    ).toEqual({
      text: '',
      task: null,
      agent: 'codex',
      model: 'codex-default',
      autonomy: 'autonomous',
      runner: 'old',
      size: '8x32',
      imageChannel: 'canary',
      keepAwakeHours: 4,
      effort: undefined,
      fast: undefined,
    });
  });

  it('leaves a choice the person did not make unmade', () => {
    expect(createBody(nextDraft(draft({ text: 'Go' })), context)).toBeNull();
    expect(createBody({ ...nextDraft(draft({ text: 'Go' })), text: 'Next' }, context)).toEqual({
      message: 'Next',
      project: 'app',
    });
  });
});

describe('the capacity line follows the resolved runner (ADR-0054, 2026-12-09)', () => {
  const starts = { would_queue: false, message: 'Starts now.' };
  const queues = {
    would_queue: true,
    reason: 'no_free_seat',
    message: 'All capacity is busy; the thread will queue.',
  };
  // A Codex login held on the worktree runner: a second thread starts there and queues elsewhere.
  const withCapacity = {
    ...options,
    capacity: { codex: queues },
    runners: [
      { ...runner('lab', ['start_from_v1']), capacity: { codex: queues } },
      { ...runner('managed-local', [], true), capacity: { codex: starts } },
    ],
  } as unknown as ThreadOptions;

  it('reads the picked runner, then the preselected one', () => {
    expect(
      draftCapacity(draft({ runner: 'managed-local' }), withCapacity, undefined, 'codex'),
    ).toEqual(starts);
    // The instance default (lab) is preselected: it queues there.
    expect(draftCapacity(draft({}), withCapacity, undefined, 'codex')).toEqual(queues);
  });

  it('a Docker pick queues even when the runner-less answer starts', () => {
    const runnerLessStarts = {
      ...withCapacity,
      capacity: { codex: starts },
      default_runner: { name: 'managed-local', allowed: true, state: 'online' },
    } as unknown as ThreadOptions;
    expect(draftCapacity(draft({ runner: 'lab' }), runnerLessStarts, undefined, 'codex')).toEqual(
      queues,
    );
    expect(draftCapacity(draft({}), runnerLessStarts, undefined, 'codex')).toEqual(starts);
  });

  it('falls back to the runner-less answer without a runner entry', () => {
    expect(draftCapacity(draft({ runner: 'old' }), withCapacity, undefined, 'codex')).toEqual(
      queues,
    );
    expect(
      draftCapacity(draft({ runner: 'old' }), withCapacity, undefined, 'claude'),
    ).toBeUndefined();
  });
});

describe('the agent a new thread can use (OS5b-1)', () => {
  const NOT_CONNECTED = {
    code: 'not_connected',
    reason: 'Not connected',
    detail: 'Connect a Claude account in AI accounts.',
  } as const;
  const CLI_MISSING = {
    code: 'cli_not_found',
    reason: 'CLI not found',
    detail: 'Claude Code is not installed on this computer.',
  };
  /** The options with `patch` applied to one agent. */
  const withAgent = (agent: string, patch: Record<string, unknown>): ThreadOptions => ({
    ...options,
    agents: options.agents.map((a) => (a.agent === agent ? { ...a, ...patch } : a)),
  });
  const hostMissing = withAgent('claude', {
    host: { unavailable: CLI_MISSING, default_model: '', models: [], model_options: [] },
  });

  it('starts from the default agent, and on the host runner skips one whose CLI is missing', () => {
    expect(draftAgent(draft({}), hostMissing, project)).toBe('claude');
    expect(draftUnavailable(draft({}), hostMissing, project)).toBeNull();
    const local = draft({ runner: 'managed-local' });
    expect(draftAgent(local, hostMissing, project)).toBe('codex');
    expect(draftUnavailable(local, hostMissing, project)).toBeNull();
    // An agent the person picked stays picked, and says why it cannot start.
    const picked = draft({ runner: 'managed-local', agent: 'claude' });
    expect(draftAgent(picked, hostMissing, project)).toBe('claude');
    expect(draftUnavailable(picked, hostMissing, project)).toMatchObject({
      code: 'cli_not_found',
    });
  });

  it('treats any host runner as this computer, not only the managed one', () => {
    const custom: ThreadOptions = {
      ...hostMissing,
      runners: [...(hostMissing.runners ?? []), { ...runner('lab-host', []), kind: 'host' }],
    };
    const onCustom = draft({ runner: 'lab-host' });
    expect(draftAgent(onCustom, custom, project)).toBe('codex');
    const picked = draft({ runner: 'lab-host', agent: 'claude' });
    expect(draftUnavailable(picked, custom, project)).toMatchObject({ code: 'cli_not_found' });
  });

  it('keeps the server default when no agent can be used, and says why', () => {
    const nothing: ThreadOptions = {
      ...options,
      agents: options.agents.map((a) => ({ ...a, unavailable: NOT_CONNECTED })),
    };
    expect(draftAgent(draft({}), nothing, project)).toBe('claude');
    expect(draftUnavailable(draft({}), nothing, project)?.detail).toBe(
      'Connect a Claude account in AI accounts.',
    );
  });

  it("sends the agent whenever the thread's agent is not the server's default", () => {
    expect(
      createBody(draft({ text: 'Go', runner: 'managed-local' }), {
        ...context,
        options: hostMissing,
      }),
    ).toEqual({ message: 'Go', project: 'app', agent: 'codex', runner: 'managed-local' });
    expect(createBody(draft({ text: 'Go', agent: 'claude' }), context)).toEqual({
      message: 'Go',
      project: 'app',
    });
  });

  it('checks the model against the catalog of the place the thread runs (M3)', () => {
    const hostListed = withAgent('claude', {
      host: {
        default_model: 'claude-host',
        models: ['claude-host'],
        model_options: [
          { id: 'claude-host', label: 'Host', efforts: ['low'], default_effort: null, fast: false },
        ],
      },
    });
    const ctx = { ...context, options: hostListed };
    expect(draftModel(draft({ runner: 'managed-local' }), hostListed, project)).toBe('claude-host');
    expect(draftModel(draft({}), hostListed, project)).toBe('claude-default');
    expect(
      createBody(
        draft({ text: 'Go', runner: 'managed-local', model: 'claude-host', effort: 'low' }),
        ctx,
      ),
    ).toEqual({
      message: 'Go',
      project: 'app',
      runner: 'managed-local',
      model: 'claude-host',
      effort: 'low',
    });
    // The image does not list it: on a remote runner the default model applies.
    expect(createBody(draft({ text: 'Go', model: 'claude-host' }), ctx)).toEqual({
      message: 'Go',
      project: 'app',
    });
  });
});

describe("Home's Start a thread (plan E16)", () => {
  const project = {
    slug: 'acme',
    repos: [],
    skills: ['release-notes'],
  } as unknown as ProjectOption;
  const context = { options, project, projectSlug: 'acme' };
  const box = { text: 'Go', task: null, context: [] as string[] };
  /** A composer draft with every choice Home does not show. */
  const composer: NewThreadDraft = {
    text: 'Unsent composer text',
    task: { ref: 'T-1', title: 'Prepare the product demo' },
    agent: 'claude',
    model: 'claude-big',
    effort: 'max',
    fast: true,
    autonomy: 'auto',
    plan: true,
    runner: 'old',
    size: '8x32',
    imageChannel: 'canary',
    keepAwakeHours: 3,
    baseBranch: 'release/1.2',
    skills: ['incident-summary'],
  };

  it('starts from the sticky picks only: no text, task, permission, plan, branch, skills, channel or hours', () => {
    expect(homePicks(composer)).toEqual({
      ...emptyDraft(),
      agent: 'claude',
      model: 'claude-big',
      effort: 'max',
      fast: true,
      runner: 'old',
      size: '8x32',
    });
  });

  it('sends the box and the picks Home shows, never a hidden composer choice', () => {
    expect(homeBody(homePicks(composer), box, context)).toEqual({
      message: 'Go',
      project: 'acme',
      model: 'claude-big',
      effort: 'max',
      fast: true,
      runner: 'old',
      size: '8x32',
    });
  });

  it('sends the task and the context of the pills', () => {
    expect(
      homeBody(
        emptyDraft(),
        { text: '', task: { ref: 'T-1', title: 'Prepare the product demo' }, context: ['M-41'] },
        context,
      ),
    ).toEqual({
      message: 'Work on [[T-1]].',
      title: 'Prepare the product demo',
      task: 'T-1',
      project: 'acme',
      context: ['M-41'],
    });
  });

  it('sends the permission picked on Home, and nothing when there is nothing to send', () => {
    expect(homeBody({ ...emptyDraft(), autonomy: 'ask' }, box, context)).toMatchObject({
      autonomy: 'ask',
    });
    expect(homeBody(emptyDraft(), { text: ' ', task: null, context: ['M-41'] }, context)).toBe(
      null,
    );
  });

  it('writes back only the sticky picks', () => {
    expect(stickyPicks({ ...composer, autonomy: 'ask' })).toEqual({
      agent: 'claude',
      model: 'claude-big',
      effort: 'max',
      fast: true,
      runner: 'old',
      size: '8x32',
    });
  });
});
