import { describe, expect, it } from 'vitest';
import { ApiError } from '@wrapt/api-client/query';
import type { Thread } from '../types';
import { placeErrors, recoveryDraft, refusalIsStored } from './pane-helpers';

const problem = (reason: string | undefined, errors: [string, string][]): ApiError =>
  new ApiError({
    kind: 'validation',
    status: 422,
    message: 'invalid',
    problem: {
      type: 'about:blank',
      title: 'Invalid',
      status: 422,
      ...(reason ? { reason } : {}),
      errors: errors.map(([pointer, message]) => ({ pointer, code: 'invalid', message })),
    },
  } as never);

describe('placeErrors', () => {
  it('puts a plan_first refusal under the + menu (TC5)', () => {
    expect(
      placeErrors(problem(undefined, [['/plan_first', 'This model has no plan mode.']])),
    ).toEqual({ plus: 'This model has no plan mode.' });
  });

  it('puts each pointer under the chip that names its field', () => {
    const placed = placeErrors(
      problem(undefined, [
        ['/runner', 'No runner'],
        ['/keep_awake_hours', 'Use 1 to 8 hours.'],
        ['/base_branch', 'No branch'],
        ['/project', 'No project'],
        ['/model', 'No model'],
        ['/autonomy', 'No autonomy'],
        ['/message', 'Too long'],
      ]),
    );
    expect(placed).toEqual({
      machine: 'No runner',
      branch: 'No branch',
      project: 'No project',
      model: 'No model',
      permission: 'No autonomy',
      line: 'Too long',
    });
  });

  it('puts the task and skills under the box', () => {
    // The effort and fast mode sit under the model chip.
    expect(placeErrors(problem(undefined, [['/effort', 'Not for this model']]))).toEqual({
      model: 'Not for this model',
    });
    expect(placeErrors(problem(undefined, [['/fast', 'No fast mode']]))).toEqual({
      model: 'No fast mode',
    });
    expect(placeErrors(problem(undefined, [['/task', 'Not available']]))).toEqual({
      line: 'Not available',
    });
    expect(placeErrors(problem(undefined, [['/skills/0', 'Unknown skill']]))).toEqual({
      line: 'Unknown skill',
    });
  });

  it('says an archived project was archived', () => {
    expect(placeErrors(problem('project_archived', [['/project', 'Archived']]))).toEqual({
      project: 'This project was archived; switch to another project',
    });
  });
});

describe('refusalIsStored', () => {
  const answer = (status: number, code: string, extra: Record<string, unknown> = {}): ApiError =>
    new ApiError({
      kind: 'conflict',
      status,
      problem: { type: 'about:blank', title: code, status, code, ...extra },
    } as never);

  it('is every 4xx the server keeps for the key: a new key is needed', () => {
    expect(refusalIsStored(answer(403, 'forbidden', { reason: 'agents_frozen' }))).toBe(true);
    expect(refusalIsStored(answer(409, 'conflict', { reason: 'runner_unconfigured' }))).toBe(true);
    expect(refusalIsStored(answer(422, 'validation_failed'))).toBe(true);
    expect(refusalIsStored(answer(409, 'conflict', { completed_status: 422 }))).toBe(true);
  });

  it('keeps the key while the request may still run or may have succeeded', () => {
    expect(refusalIsStored(answer(409, 'idempotency_in_progress'))).toBe(false);
    expect(refusalIsStored(answer(429, 'rate_limited'))).toBe(false);
    expect(refusalIsStored(answer(503, 'internal'))).toBe(false);
    expect(refusalIsStored(answer(409, 'conflict', { completed_status: 201 }))).toBe(false);
    expect(refusalIsStored(new TypeError('Failed to fetch'))).toBe(false);
  });
});

describe('recoveryDraft', () => {
  const base = {
    goal: 'Check the links',
    agent: 'codex',
    model: 'gpt-x',
    effort: 'high',
    fast: false,
    autonomy: 'ask',
    size: '8x32',
    image_channel: 'canary',
    task: null,
    runner: null,
  } as unknown as Thread;

  it('is a whole draft: the first message and settings, and every other choice cleared', () => {
    const draft = recoveryDraft(base);
    expect(draft).toStrictEqual({
      text: 'Check the links',
      task: null,
      agent: 'codex',
      model: 'gpt-x',
      effort: 'high',
      fast: false,
      autonomy: 'ask',
      runner: undefined,
      size: '8x32',
      imageChannel: 'canary',
      keepAwakeHours: undefined,
      baseBranch: undefined,
      skills: undefined,
    });
  });

  it('copies the runner, the task and the library skills when the thread has them', () => {
    expect(
      recoveryDraft({
        ...base,
        runner: { name: 'mac-mini' },
        task: { ref: 'T-1', title: null },
        skills: [
          { name: 'writer', builtin: false },
          { name: 'core', builtin: true },
        ],
      } as unknown as Thread),
    ).toMatchObject({
      runner: 'mac-mini',
      task: { ref: 'T-1', title: null },
      skills: ['writer'],
    });
  });

  it('gives no text for D2’s sentence of the thread’s task, so the send is titled after it', () => {
    const task = { ref: 'T-7', title: 'Fix the login redirect' };
    expect(recoveryDraft({ ...base, goal: 'Work on [[T-7]].', task } as Thread)).toMatchObject({
      text: '',
      task,
    });
    // Another task's sentence, or a longer goal, is the person's own text.
    expect(recoveryDraft({ ...base, goal: 'Work on [[T-8]].', task } as Thread).text).toBe(
      'Work on [[T-8]].',
    );
    expect(recoveryDraft({ ...base, goal: '' }).text).toBe('');
  });
});
