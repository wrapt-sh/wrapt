import { http, HttpResponse, type HttpHandler } from 'msw';
import type { Ask, AskList, AskStep, AskTurn } from '@/shell/ask/api';
import { authenticate, authenticateUnsafe, jsonBody, problem, roleOf } from './http';
import { emitNotify } from './realtime';

/**
 * Home's Ask (ADR-0129 decision 10, as HL2 built it): `/api/v1/asks` over a scripted answerer, for
 * `pnpm dev:mock`, the visual specs and the screen tests. Fictional data only.
 *
 * - `POST /asks` and `POST /asks/{id}/turns` store a running turn and answer `202`; the turn then
 *   takes one step every `stepMs` ("Searching A/B tests", "Reading AB-14") and ends answered, with
 *   the answer's citations. Every step and the end send the kind-only `user:me` notice
 *   `shell.ask.updated`, as the server does.
 * - The limits: 20 turns an hour (`429` with `Retry-After`), one running ask (`409 ask_running`),
 *   six turns (`409 ask_closed`). Guests get `403`; another person's ask is `404`.
 * - `GET` shows a turn still running 150 s after it started as `failed`/`interrupted`.
 * - A question that starts with `/fail`, `/limit` or `/access` ends that way, and `/rate` is refused
 *   for the hour (the mockup's console words). The scenario key `wrapt.mock.ask` holds turns:
 *   `hold` keeps each turn running at its last step (the visual specs' running state).
 * - The scenario key `wrapt.mock.askRecent` = `1` starts each person's list with the mockup's five
 *   recent questions (`LP_RECENT`), answered 2 h to 2 days ago (the ⌘J overlay's visual spec, HL7).
 *
 * Tests drive it through `mockAsks`: `hold` stops the script after the first step until
 * `advanceMockAsk`, `silent` sends no notices (a server that died), `startedAgoMs` dates new turns
 * back, and `script` replaces the answers.
 */

export const MOCK_ASK_KEY = 'wrapt.mock.ask';
export const MOCK_ASK_RECENT_KEY = 'wrapt.mock.askRecent';

/** What one turn does. */
export interface MockAskScript {
  steps: readonly { tool: string; label: string }[];
  /** `answered` with `answer`, or a failed turn's code. */
  outcome: 'answered' | 'ask_limit' | 'ask_failed' | 'ask_access_changed';
  answer?: string;
  citations?: readonly string[];
}

interface Stored {
  ask: Ask;
  owner: string;
  timers: ReturnType<typeof setTimeout>[];
  /** Turns created, with when (the hourly count). */
}

interface MockAsks {
  asks: Map<string, Stored>;
  /** Every POST, oldest first. */
  writes: { path: string; body: unknown; idempotencyKey: string | null }[];
  /** When each person's turns were admitted (the hourly limit). */
  admitted: Map<string, number[]>;
  /** Hold every new turn after its first step until `advanceMockAsk`. */
  hold: boolean;
  /** No notices: a server whose process died. */
  silent: boolean;
  /** Milliseconds between steps. */
  stepMs: number;
  /** New turns start this long ago (the 150 s read). */
  startedAgoMs: number;
  /** The `202` of a new question arrives this late, as the turn was when it was admitted (tests). */
  acceptDelayMs: number;
  /** Replaces the scripted answers (tests). */
  script: ((question: string, context: readonly string[]) => MockAskScript) | null;
  /** `not_configured` or `disabled`: Ask is off (`503`, and bootstrap says so). */
  off: 'not_configured' | 'disabled' | null;
}

export const mockAsks: MockAsks = {
  asks: new Map(),
  writes: [],
  admitted: new Map(),
  hold: false,
  silent: false,
  stepMs: 600,
  startedAgoMs: 0,
  acceptDelayMs: 0,
  script: null,
  off: null,
};

export function resetMockAsks(): void {
  for (const stored of mockAsks.asks.values()) for (const t of stored.timers) clearTimeout(t);
  mockAsks.asks.clear();
  mockAsks.writes.length = 0;
  mockAsks.admitted.clear();
  mockAsks.hold = false;
  mockAsks.silent = false;
  mockAsks.stepMs = 600;
  mockAsks.startedAgoMs = 0;
  mockAsks.acceptDelayMs = 0;
  mockAsks.script = null;
  mockAsks.off = null;
}

function scenario(key = MOCK_ASK_KEY): string | null {
  try {
    return globalThis.localStorage.getItem(key);
  } catch {
    return null;
  }
}

/** `Bootstrap.ask` for the mock session (plan E15): members and admins, unless Ask is off. */
export function mockAskAvailability(role: string): { available: boolean; reason: string | null } {
  if (role === 'guest') return { available: false, reason: 'guest' };
  if (mockAsks.off) return { available: false, reason: mockAsks.off };
  return { available: true, reason: null };
}

const MODEL = 'claude-opus-5-5';
const HOUR = 60 * 60 * 1000;
const LIMIT = 20;
const INTERRUPTED_AFTER_MS = 150_000;

const step = (tool: string, label: string) => ({ tool, label });

/** The scripted answers: true to the mock's data, as the mockup's `lpScript`. */
function defaultScript(question: string, context: readonly string[]): MockAskScript {
  const words = `${question} ${context.join(' ')}`.toLowerCase();
  if (words.startsWith('/limit'))
    return {
      steps: [
        step('search.query', 'Searching tasks'),
        step('search.query', 'Searching meetings'),
        step('search.query', 'Searching notes'),
        step('tasks.get', 'Reading T-205'),
      ],
      outcome: 'ask_limit',
    };
  if (words.startsWith('/fail'))
    return { steps: [step('search.query', 'Searching company records')], outcome: 'ask_failed' };
  if (words.startsWith('/access'))
    return {
      steps: [step('search.query', 'Searching company records')],
      outcome: 'ask_access_changed',
    };
  if (/ab-14|annual|pricing/.test(words))
    return {
      steps: [
        step('ab.search_experiments', 'Searching A/B tests'),
        step('ab.get_experiment', 'Reading AB-14'),
        step('meetings.get', 'Reading M-41'),
      ],
      outcome: 'answered',
      citations: ['AB-14', 'M-41', 'T-224'],
      answer:
        '[[AB-14]] reaches its planned end date today at 67% of its planned sample. Variant B (annual default) leads on checkout started per pricing visitor: 4.61% against 4.07% for the control, +13.3% relative (an interim read: the test has not reached its sample).\n\nThe guardrails are flat: downgrade requests 3 against 2, refunds within 14 days 1 against 0.\n\nProposal: do not call it today. The team agreed in [[M-41]] to extend the test to 21 days rather than call it early, tracked in [[T-224]]. Decide when it ends on Oct 27.',
    };
  if (context.length > 0) {
    const named = context.slice(0, 3);
    return {
      steps: [
        step('search.query', 'Searching company records'),
        ...named.slice(0, 2).map((ref) => step('wrapt.get', `Reading ${ref}`)),
      ],
      outcome: 'answered',
      citations: named,
      answer: `I read ${named.map((ref) => `[[${ref}]]`).join(', ')}. Open one to read it in full, or continue in a thread to work on it.`,
    };
  }
  return {
    steps: [step('search.query', 'Searching company records')],
    outcome: 'answered',
    citations: [],
    answer:
      'I could not find anything about this in what you can open. Name a task, deal, note or meeting and ask again.',
  };
}

const MESSAGES: Record<string, string> = {
  ask_limit:
    'This question needed more steps than Ask allows. Try a narrower question, or continue in a thread.',
  ask_access_changed: 'Your access changed since this answer; ask again.',
  interrupted: 'The answer was interrupted; ask again.',
  ask_failed: 'The answer could not be made; try again.',
};
const problemOf = (code: string) => ({
  code,
  message: MESSAGES[code] ?? MESSAGES.ask_failed ?? '',
});

function notice(): void {
  if (!mockAsks.silent) emitNotify('user:me', { kind: 'shell.ask.updated' });
}

/** The ask as `GET` shows it: a turn running past 150 s reads as interrupted (HL2 as built). */
function view(ask: Ask): Ask {
  const now = Date.now();
  const turns = ask.turns.map((turn) =>
    turn.state === 'running' && now - Date.parse(turn.started_at) > INTERRUPTED_AFTER_MS
      ? { ...turn, state: 'failed' as const, error: problemOf('interrupted') }
      : turn,
  );
  const last = turns.at(-1);
  return structuredClone({ ...ask, turns, state: last?.state ?? ask.state });
}

/** Runs the turn's script: one step every `stepMs`, then its end. */
function run(stored: Stored, seq: number, script: MockAskScript): void {
  const turn = (): AskTurn | undefined => stored.ask.turns.find((t) => t.seq === seq);
  const at = () => new Date().toISOString();
  const held = mockAsks.hold || scenario() === 'hold';
  const steps = script.steps;
  const advance = (index: number): void => {
    const current = turn();
    if (current?.state !== 'running') return;
    if (index < steps.length) {
      const done = current.steps.map((s) =>
        s.state === 'running' ? { ...s, state: 'done', finished_at: at() } : s,
      );
      const next = steps[index];
      if (next)
        current.steps = [
          ...done,
          {
            tool: next.tool,
            label: next.label,
            state: 'running',
            started_at: at(),
            finished_at: null,
          },
        ];
      notice();
      // Held turns stop after their first step (tests) or at their last one (`wrapt.mock.ask`).
      if (mockAsks.hold && index === 0) return;
      if (held && index === steps.length - 1) return;
      stored.timers.push(
        setTimeout(() => {
          advance(index + 1);
        }, mockAsks.stepMs),
      );
      return;
    }
    finish(stored, seq, script);
  };
  stored.timers.push(
    setTimeout(
      () => {
        advance(0);
      },
      Math.min(mockAsks.stepMs, 200),
    ),
  );
}

function finish(stored: Stored, seq: number, script: MockAskScript): void {
  const current = stored.ask.turns.find((t) => t.seq === seq);
  if (current?.state !== 'running') return;
  const now = new Date().toISOString();
  current.steps = current.steps.map((s): AskStep =>
    s.state === 'running' ? { ...s, state: 'done', finished_at: now } : s,
  );
  current.finished_at = now;
  if (script.outcome === 'answered') {
    current.state = 'answered';
    current.answer_md = script.answer ?? '';
    current.citations = [...(script.citations ?? [])];
    current.model = MODEL;
    current.prompt_version = 1;
  } else {
    current.state = 'failed';
    current.error = problemOf(script.outcome);
    current.model = MODEL;
    current.prompt_version = 1;
  }
  stored.ask.state = current.state;
  notice();
}

/**
 * Withholds an ask as the server does after an access change (HL2 as built): only the questions,
 * states, times and AI label are served, and follow-ups are refused (`409 ask_closed`).
 */
export function withholdMockAsk(id: string): void {
  const stored = mockAsks.asks.get(id);
  if (!stored) return;
  const changed = problemOf('ask_access_changed');
  stored.ask.error = changed;
  stored.ask.turns = stored.ask.turns.map((turn) => ({
    ...turn,
    context: [],
    steps: [],
    answer_md: null,
    citations: [],
    error: turn.answer_md === null ? turn.error : changed,
  }));
  notice();
}

/** Moves a held turn on: its next step, or its end once every step is done (tests). */
export function advanceMockAsk(id: string): void {
  const stored = mockAsks.asks.get(id);
  const current = stored?.ask.turns.at(-1);
  if (!stored || current?.state !== 'running') return;
  const script = (mockAsks.script ?? defaultScript)(current.question, current.context);
  const index = current.steps.length;
  if (index < script.steps.length) {
    const next = script.steps[index];
    const now = new Date().toISOString();
    current.steps = [
      ...current.steps.map((s): AskStep =>
        s.state === 'running' ? { ...s, state: 'done', finished_at: now } : s,
      ),
      ...(next
        ? [
            {
              tool: next.tool,
              label: next.label,
              state: 'running',
              started_at: now,
              finished_at: null,
            },
          ]
        : []),
    ];
    notice();
    return;
  }
  finish(stored, current.seq, script);
}

/** The mock's copy of an ask (tests read it as the server would hold it). */
export function mockAsk(id: string): Ask | undefined {
  const stored = mockAsks.asks.get(id);
  return stored ? structuredClone(stored.ask) : undefined;
}

function newTurn(seq: number, question: string, context: readonly string[]): AskTurn {
  return {
    seq,
    question,
    context: [...context],
    state: 'running',
    steps: [],
    answer_md: null,
    citations: [],
    error: null,
    model: null,
    prompt_version: null,
    started_at: new Date(Date.now() - mockAsks.startedAgoMs).toISOString(),
    finished_at: null,
  };
}

const NO_STORE = { 'Cache-Control': 'no-store' };

/** The question and the context of a body, or the `422` that refuses them. */
function readQuestion(
  body: Record<string, unknown>,
): { question: string; context: string[] } | Response {
  const question = typeof body.question === 'string' ? body.question.trim() : '';
  const context = Array.isArray(body.context)
    ? body.context.filter((r): r is string => typeof r === 'string')
    : [];
  const errors: { pointer: string; code: string; message: string }[] = [];
  if (question === '' || question.length > 4000)
    errors.push({
      pointer: '/question',
      code: 'invalid',
      message: 'A question is 1 to 4,000 characters.',
    });
  if (context.length > 10)
    errors.push({ pointer: '/context', code: 'invalid', message: 'At most 10 context refs.' });
  return errors.length > 0
    ? problem(422, 'validation_failed', 'The question cannot be asked as sent.', { errors })
    : { question, context };
}

/** The hourly limit, the one running ask, and the scripted `/rate`; `undefined` admits. */
function refuse(owner: string, question: string): Response | undefined {
  const now = Date.now();
  const times = (mockAsks.admitted.get(owner) ?? []).filter((t) => now - t < HOUR);
  mockAsks.admitted.set(owner, times);
  if (times.length >= LIMIT || question.startsWith('/rate')) {
    const first = times[0] ?? now - 19 * 60 * 1000;
    const retryAfter = Math.max(1, Math.ceil((first + HOUR - now) / 1000));
    return HttpResponse.json(
      {
        type: 'https://wrapt.example/problems/rate_limited',
        title: 'Too many requests',
        status: 429,
        code: 'rate_limited',
        detail: 'Ask answers at most 20 questions an hour.',
        retry_after: retryAfter,
      },
      {
        status: 429,
        headers: {
          'Content-Type': 'application/problem+json',
          'Retry-After': String(retryAfter),
          'RateLimit-Policy': `"ask";q=${String(LIMIT)};w=3600`,
          RateLimit: `"ask";r=0;t=${String(retryAfter)}`,
        },
      },
    );
  }
  for (const stored of mockAsks.asks.values())
    if (stored.owner === owner && stored.ask.turns.at(-1)?.state === 'running')
      return problem(409, 'ask_running', 'Another answer is running');
  return undefined;
}

function admit(owner: string): void {
  mockAsks.admitted.set(owner, [...(mockAsks.admitted.get(owner) ?? []), Date.now()]);
}

function ownAsk(id: string, owner: string): Stored | undefined {
  const stored = mockAsks.asks.get(id);
  return stored?.owner === owner ? stored : undefined;
}

/** The mockup's recent questions (`LP_RECENT` in mockup/views.js), with their context. */
const RECENT: readonly { question: string; context: readonly string[]; hoursAgo: number }[] = [
  { question: 'Summarize AB-14 and propose a decision', context: ['AB-14'], hoursAgo: 2 },
  { question: 'Which companies have a next action past its date?', context: [], hoursAgo: 3 },
  { question: 'What did the Growth sync agree?', context: ['M-41'], hoursAgo: 26 },
  { question: 'Where is the Halcyon onboarding checklist?', context: [], hoursAgo: 30 },
  { question: 'Which A/B tests are running and when do they end?', context: [], hoursAgo: 50 },
];

/** Starts `owner`'s list with the recent questions, answered, once (`wrapt.mock.askRecent`). */
function seedRecent(owner: string): void {
  if (scenario(MOCK_ASK_RECENT_KEY) !== '1') return;
  if ([...mockAsks.asks.values()].some((stored) => stored.owner === owner)) return;
  const now = Date.now();
  for (const { question, context, hoursAgo } of RECENT) {
    const at = new Date(now - hoursAgo * HOUR);
    const script = defaultScript(question, context);
    const turn: AskTurn = {
      ...newTurn(1, question, context),
      state: 'answered',
      steps: script.steps.map((s) => ({
        tool: s.tool,
        label: s.label,
        state: 'done',
        started_at: at.toISOString(),
        finished_at: at.toISOString(),
      })),
      answer_md: script.answer ?? '',
      citations: [...(script.citations ?? [])],
      model: MODEL,
      prompt_version: 1,
      started_at: at.toISOString(),
      finished_at: at.toISOString(),
    };
    const ask: Ask = {
      id: crypto.randomUUID(),
      project: 'default',
      state: 'answered',
      created_at: at.toISOString(),
      expires_at: new Date(at.getTime() + 30 * 24 * HOUR).toISOString(),
      error: null,
      turns: [turn],
    };
    mockAsks.asks.set(ask.id, { ask, owner, timers: [] });
  }
}

export const askHandlers: HttpHandler[] = [
  http.post('/api/v1/asks', async ({ request }) => {
    const auth = authenticateUnsafe(request);
    if (auth instanceof Response) return auth;
    if (roleOf(auth) === 'guest') return problem(403, 'forbidden', 'Guests cannot ask');
    if (mockAsks.off)
      return problem(503, 'service_unavailable', 'Ask is not available', {
        detail: 'Ask is not available on this instance.',
        reason: mockAsks.off,
      });
    const body = await jsonBody(request);
    if (body instanceof Response) return body;
    mockAsks.writes.push({
      path: '/api/v1/asks',
      body,
      idempotencyKey: request.headers.get('Idempotency-Key'),
    });
    const read = readQuestion(body);
    if (read instanceof Response) return read;
    if (typeof body.project !== 'string' || body.project === '')
      return problem(422, 'validation_failed', 'The question cannot be asked as sent.', {
        errors: [{ pointer: '/project', code: 'required', message: 'Name the project.' }],
      });
    const owner = auth.user.user.id;
    const refused = refuse(owner, read.question);
    if (refused) return refused;
    admit(owner);
    const now = new Date();
    const ask: Ask = {
      id: crypto.randomUUID(),
      project: body.project,
      state: 'running',
      created_at: now.toISOString(),
      expires_at: new Date(now.getTime() + 30 * 24 * HOUR).toISOString(),
      error: null,
      turns: [newTurn(1, read.question, read.context)],
    };
    const stored: Stored = { ask, owner, timers: [] };
    mockAsks.asks.set(ask.id, stored);
    run(stored, 1, (mockAsks.script ?? defaultScript)(read.question, read.context));
    const accepted = view(ask);
    if (mockAsks.acceptDelayMs > 0)
      await new Promise((resolve) => setTimeout(resolve, mockAsks.acceptDelayMs));
    return HttpResponse.json(accepted, { status: 202, headers: NO_STORE });
  }),

  http.post<{ id: string }>('/api/v1/asks/:id/turns', async ({ request, params }) => {
    const auth = authenticateUnsafe(request);
    if (auth instanceof Response) return auth;
    if (roleOf(auth) === 'guest') return problem(403, 'forbidden', 'Guests cannot ask');
    const owner = auth.user.user.id;
    const stored = ownAsk(params.id, owner);
    if (!stored) return problem(404, 'not_found', 'Not found');
    const body = await jsonBody(request);
    if (body instanceof Response) return body;
    mockAsks.writes.push({
      path: `/api/v1/asks/${params.id}/turns`,
      body,
      idempotencyKey: request.headers.get('Idempotency-Key'),
    });
    const read = readQuestion(body);
    if (read instanceof Response) return read;
    const last = stored.ask.turns.at(-1);
    if (last?.state === 'running') return problem(409, 'ask_running', 'Another answer is running');
    if (stored.ask.turns.length >= 6 || stored.ask.error !== null)
      return problem(409, 'ask_closed', 'This question takes no more follow-ups');
    const refused = refuse(owner, read.question);
    if (refused) return refused;
    admit(owner);
    const seq = stored.ask.turns.length + 1;
    stored.ask.turns.push(newTurn(seq, read.question, read.context));
    stored.ask.state = 'running';
    run(stored, seq, (mockAsks.script ?? defaultScript)(read.question, read.context));
    return HttpResponse.json(view(stored.ask), { status: 202, headers: NO_STORE });
  }),

  http.post<{ id: string }>('/api/v1/asks/:id\\:cancel', ({ request, params }) => {
    const auth = authenticateUnsafe(request);
    if (auth instanceof Response) return auth;
    const stored = ownAsk(params.id, auth.user.user.id);
    if (!stored) return problem(404, 'not_found', 'Not found');
    mockAsks.writes.push({
      path: `/api/v1/asks/${params.id}:cancel`,
      body: null,
      idempotencyKey: request.headers.get('Idempotency-Key'),
    });
    const last = stored.ask.turns.at(-1);
    if (last?.state === 'running') {
      for (const t of stored.timers) clearTimeout(t);
      stored.timers = [];
      const now = new Date().toISOString();
      last.steps = last.steps.map((s): AskStep =>
        s.state === 'running' ? { ...s, state: 'done', finished_at: now } : s,
      );
      last.state = 'canceled';
      last.finished_at = now;
      stored.ask.state = 'canceled';
      notice();
    }
    return new HttpResponse(null, { status: 202, headers: NO_STORE });
  }),

  http.get<{ id: string }>('/api/v1/asks/:id', ({ params }) => {
    const auth = authenticate();
    if (auth instanceof Response) return auth;
    const stored = ownAsk(params.id, auth.user.user.id);
    if (!stored) return problem(404, 'not_found', 'Not found');
    return HttpResponse.json(view(stored.ask), { headers: NO_STORE });
  }),

  http.get('/api/v1/asks', ({ request }) => {
    const auth = authenticate();
    if (auth instanceof Response) return auth;
    seedRecent(auth.user.user.id);
    const limit = Math.min(
      20,
      Math.max(1, Number(new URL(request.url).searchParams.get('limit') ?? 20)),
    );
    const items: AskList['items'] = [...mockAsks.asks.values()]
      .filter((s) => s.owner === auth.user.user.id)
      .map((s) => view(s.ask))
      .sort((a, b) => b.created_at.localeCompare(a.created_at))
      .slice(0, limit)
      .map((ask) => ({
        id: ask.id,
        project: ask.project,
        question: ask.turns[0]?.question ?? '',
        state: ask.state,
        created_at: ask.created_at,
      }));
    return HttpResponse.json({ items }, { headers: NO_STORE });
  }),
];
