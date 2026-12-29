import { act, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { http } from 'msw';
import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import { clearClientState } from '@/data/session';
import { advanceMockAsk, mockAsk, mockAsks, resetMockAsks, withholdMockAsk } from '@/mocks/asks';
import { MOCK_USERS } from '@/mocks/fixtures';
import { problem } from '@/mocks/http';
import { emitFrame, emitNotify } from '@/mocks/realtime';
import { mockThreads } from '@/mocks/threads';
import { mockBootstrap } from '@/shell/mocks/user';
import { initProjects, resetProjects } from '@/shell/projects/store';
import { open, server, setupThreadsWorld, startRealtime } from '@/test/threads/harness';

/*
 * Home's Ask (HL6; E5 to E7, E13, E15; ADR-0129):
 * the shell's `ask` launch mode, `useAsk` with the refetch rules of E6, and the answer card in every
 * state, over the real route tree, the `/asks` mock and the mock socket. Fictional data only.
 */
setupThreadsWorld();

const ASK_ON = { ask: { available: true, reason: null } };
const MAYA = MOCK_USERS[0]?.user.id ?? '';

/** The Default project; `modules` switch modules off in it (isolation on, PRJ-FR-11). */
function asProject(modules: { id: string; enabled: boolean }[] = []): void {
  initProjects({
    ...mockBootstrap,
    isolation: modules.length > 0,
    projects: [{ id: 'p-default', slug: 'default', name: 'Default', role: 'member', modules }],
  });
}

beforeEach(() => {
  resetMockAsks();
  asProject();
});
afterEach(async () => {
  resetMockAsks();
  server.resetHandlers();
  await clearClientState();
  resetProjects();
});

/** Home with Ask on and the socket connected (notices reach the page). */
async function home(options: { socket?: boolean; ask?: boolean; url?: string } = {}) {
  if (options.socket !== false) startRealtime();
  const view = await open(options.url ?? '/', undefined, {
    bootstrap:
      options.ask === false ? { ask: { available: false, reason: 'not_configured' } } : ASK_ON,
  });
  return { ...view, user: userEvent.setup() };
}
const box = () => screen.findByRole('region', { name: 'Ask' });
const input = () => screen.findByRole('textbox', { name: 'Ask a question' });
const card = () => screen.findByRole('region', { name: 'Answer' });
const theAsk = (): string => {
  const id = [...mockAsks.asks.keys()].at(-1);
  if (id === undefined) throw new Error('no ask was created');
  return id;
};

async function ask(user: ReturnType<typeof userEvent.setup>, question: string) {
  await user.type(await input(), question);
  await user.click(within(await box()).getByRole('button', { name: 'Send' }));
}

/** An answer the script gives at once, citing `citations`. */
function answering(answer: string, citations: readonly string[] = []) {
  mockAsks.stepMs = 5;
  mockAsks.script = () => ({
    steps: [{ tool: 'search.query', label: 'Searching company records' }],
    outcome: 'answered',
    answer,
    citations,
  });
}

describe('Ask on Home: the mode (plan E1, E15)', () => {
  it('is the default mode beside Start a thread, with the long placeholder', async () => {
    await home();
    const region = await box();
    const modes = within(region).getByRole('group', { name: 'Mode' });
    expect(within(modes).getByRole('button', { name: 'Ask' })).toHaveAttribute(
      'aria-pressed',
      'true',
    );
    expect(within(modes).getByRole('button', { name: 'Start a thread' })).toBeVisible();
    expect(await input()).toHaveAttribute(
      'placeholder',
      'Ask anything about the company, or give an agent a job. Type [[ to bring in a task, deal, note or meeting.',
    );
    // No question yet: no card.
    expect(screen.queryByRole('region', { name: 'Answer' })).toBeNull();
  });

  it('is absent when Bootstrap.ask.available is false', async () => {
    await home({ ask: false });
    expect(await screen.findByRole('region', { name: 'Start a thread' })).toBeVisible();
    expect(screen.queryByRole('group', { name: 'Mode' })).toBeNull();
    expect(screen.queryByRole('textbox', { name: 'Ask a question' })).toBeNull();
  });
});

describe('Ask on Home: a question and its answer (plan E6, E7)', () => {
  it('shows the steps as they happen, then the answer with citation chips and the AI label', async () => {
    mockAsks.hold = true;
    const { user } = await home();
    await ask(user, 'Summarize AB-14 and propose a decision');
    const answer = await card();
    expect(within(answer).getByText('Summarize AB-14 and propose a decision')).toBeVisible();
    expect(await within(answer).findByText('Searching A/B tests')).toBeVisible();
    expect(within(answer).getByRole('button', { name: 'Stop' })).toBeVisible();
    // The question left the box; Send waits while the turn runs.
    expect(await input()).toHaveValue('');
    expect(mockAsks.writes[0]).toMatchObject({
      path: '/api/v1/asks',
      body: { question: 'Summarize AB-14 and propose a decision', project: 'default' },
    });
    expect(mockAsks.writes[0]?.idempotencyKey).toBeTruthy();

    act(() => {
      advanceMockAsk(theAsk());
    });
    expect(await within(answer).findByText('Reading AB-14')).toBeVisible();
    act(() => {
      advanceMockAsk(theAsk());
      advanceMockAsk(theAsk());
      advanceMockAsk(theAsk());
    });
    expect(
      await within(answer).findByText(/reaches its planned end date today/, {}, { timeout: 3000 }),
    ).toBeVisible();
    expect(within(answer).queryByRole('button', { name: 'Stop' })).toBeNull();
    // Citation chips: inline in the answer and in the Sources row.
    expect(answer.querySelectorAll('[data-ref="AB-14"]').length).toBeGreaterThanOrEqual(2);
    expect(answer.querySelectorAll('[data-ref="T-224"]').length).toBeGreaterThanOrEqual(2);
    expect(within(answer).getByText('Sources')).toBeVisible();
    // The AI label (SHL-FR-31): the model, the prompt version and the time.
    expect(within(answer).getByText('AI')).toBeVisible();
    expect(
      within(answer).getByText(/^Claude Opus 5\.5 · shell\.ask v1 · \d\d:\d\d$/),
    ).toBeVisible();
    expect(within(answer).getByRole('button', { name: 'Copy' })).toBeVisible();
    expect(within(answer).getByRole('button', { name: 'New question' })).toBeVisible();
    // The box asks for a follow-up now.
    expect(await input()).toHaveAttribute('placeholder', 'Ask a follow-up');
  });

  it('shows the answer of a turn that ended before its 202 arrived', async () => {
    answering('Done before the page knew the ask.');
    // The turn's steps and end, and their notices, all happen before the page has the ask's id.
    mockAsks.acceptDelayMs = 400;
    const { user } = await home();
    await ask(user, 'A quick one');
    const answer = await card();
    expect(
      await within(answer).findByText('Done before the page knew the ask.', {}, { timeout: 3000 }),
    ).toBeVisible();
    expect(within(answer).queryByRole('button', { name: 'Stop' })).toBeNull();
  });

  it('renders an unverified [[X]] as its text, and a cited one as a chip', async () => {
    answering('Read [[T-205]] first; [[T-999]] is not one of the sources.', ['T-205']);
    const { user } = await home();
    await ask(user, 'What should I read?');
    const answer = await card();
    await within(answer).findByText(/is not one of the sources/);
    const text = within(answer).getByText(/is not one of the sources/);
    expect(text).toHaveTextContent('T-999 is not one of the sources.');
    expect(answer.querySelector('[data-ref="T-999"]')).toBeNull();
    expect(answer.querySelector('[data-ref="T-205"]')).not.toBeNull();
  });

  it('shows an external image in an answer as a placeholder that does not load', async () => {
    answering('The chart: ![revenue chart](https://images.example/chart.png?d=secret)');
    const { user } = await home();
    await ask(user, 'Show me the chart');
    const answer = await card();
    expect(
      await within(answer).findByRole('button', { name: 'Image from images.example · Load' }),
    ).toBeVisible();
    expect(answer.querySelector('img')).toBeNull();
  });

  it('Stop cancels the running turn, and Esc in the box does too', async () => {
    mockAsks.hold = true;
    const { user } = await home();
    await ask(user, 'Which deals moved this week?');
    const answer = await card();
    await user.click(await within(answer).findByRole('button', { name: 'Stop' }));
    expect(await within(answer).findByText('Stopped.')).toBeVisible();
    expect(within(answer).getByRole('button', { name: 'Ask again' })).toBeVisible();
    expect(mockAsks.writes.map((w) => w.path)).toContain(`/api/v1/asks/${theAsk()}:cancel`);
    expect(mockAsk(theAsk())?.turns[0]?.state).toBe('canceled');

    await user.click(within(answer).getByRole('button', { name: 'Ask again' }));
    await within(answer).findByRole('button', { name: 'Stop' });
    await user.click(await input());
    await user.keyboard('{Escape}');
    expect(await within(answer).findByText('Stopped.')).toBeVisible();
    expect(mockAsk(theAsk())?.turns[0]?.state).toBe('canceled');
  });

  it('New question clears the card and the box', async () => {
    answering('Nothing found.');
    const { user } = await home();
    await ask(user, 'Anything about Northwind?');
    const answer = await card();
    await within(answer).findByText('Nothing found.');
    await user.click(within(answer).getByRole('button', { name: 'New question' }));
    await waitFor(() => {
      expect(screen.queryByRole('region', { name: 'Answer' })).toBeNull();
    });
    expect(await input()).toHaveFocus();
    expect(await input()).toHaveAttribute(
      'placeholder',
      'Ask anything about the company, or give an agent a job. Type [[ to bring in a task, deal, note or meeting.',
    );
  });
});

describe("Ask on Home: the answer's chips follow the mockup's `chip`", () => {
  /** A chip's visible text: its icon's SVG (a task's status glyph has a title) left out. */
  const textOf = (el: Element): string => {
    const copy = el.cloneNode(true) as Element;
    for (const svg of copy.querySelectorAll('svg')) svg.remove();
    return copy.textContent.replace(/\s+/g, ' ').trim();
  };
  /** The chip of `ref` in `scope`, once its title (or its fallback) is settled. */
  const chipIn = (scope: Element, ref: string): HTMLElement => {
    const found = scope.querySelector<HTMLElement>(`[data-ref="${ref}"]`);
    if (!found) throw new Error(`no chip for ${ref}`);
    return found;
  };

  it('inline: a keyed ref shows its icon and key, any other its icon and title; Sources: the full form; an unresolved ref its key only', async () => {
    answering('[[AB-14]] came up in [[M-41]], tracked in [[T-224]]; see also [[T-9999]].', [
      'AB-14',
      'M-41',
      'T-224',
      'T-9999',
    ]);
    const { user } = await home();
    await ask(user, 'Summarize AB-14 and propose a decision');
    const answer = await card();
    await within(answer).findByText(/came up in/);
    const inline = answer.querySelector('[data-ask-answer]');
    const sources = answer.querySelector('[data-ask-sources]');
    if (!inline || !sources) throw new Error('no answer text or Sources row');

    // Inline (the mockup's `chip(ref, true)`): keyed kinds (tasks, A/B tests) show icon and key.
    await waitFor(() => {
      expect(chipIn(inline, 'AB-14')).toHaveAttribute(
        'title',
        'AB-14 · Pricing page: annual billing as the default',
      );
    });
    expect(textOf(chipIn(inline, 'AB-14'))).toBe('AB-14');
    expect(chipIn(inline, 'AB-14').querySelector('svg')).not.toBeNull();
    // A meeting shows its icon and title, not its key.
    await waitFor(() => {
      expect(textOf(chipIn(inline, 'M-41'))).toBe('Growth sync');
    });
    expect(chipIn(inline, 'M-41')).toHaveAttribute('title', 'Growth sync');
    expect(chipIn(inline, 'M-41').querySelector('svg')).not.toBeNull();
    await waitFor(() => {
      expect(chipIn(inline, 'T-224')).toHaveAttribute('title', 'T-224 · Extend AB-14 to 21 days');
    });
    expect(textOf(chipIn(inline, 'T-224'))).toBe('T-224');
    expect(chipIn(inline, 'T-224').querySelector('svg')).not.toBeNull();

    // Sources (the mockup's `chip(ref)`): keyed kinds show key and title, any other its title.
    await waitFor(() => {
      expect(textOf(chipIn(sources, 'AB-14'))).toBe(
        'AB-14 Pricing page: annual billing as the default',
      );
    });
    expect(textOf(chipIn(sources, 'M-41'))).toBe('Growth sync');
    expect(textOf(chipIn(sources, 'T-224'))).toBe('T-224 Extend AB-14 to 21 days');

    // A ref that does not resolve for this person shows its key and no title, in both places.
    for (const scope of [inline, sources]) {
      expect(textOf(chipIn(scope, 'T-9999'))).toBe('T-9999');
      expect(chipIn(scope, 'T-9999')).toHaveAttribute('title', 'T-9999');
    }
  });
});

describe('Ask on Home: access changed (plan E5)', () => {
  it('an answer withheld after an access change says so, and Ask again asks a new question', async () => {
    answering('[[T-205]] is the one.', ['T-205']);
    const { user } = await home();
    await ask(user, 'Which task is it?');
    const answer = await card();
    await within(answer).findByText(/is the one/);
    const first = theAsk();
    act(() => {
      withholdMockAsk(first);
    });
    expect(
      await within(answer).findByText('Your access changed since this answer; ask again.'),
    ).toBeVisible();
    expect(within(answer).queryByText(/is the one/)).toBeNull();
    expect(answer.querySelector('[data-ref="T-205"]')).toBeNull();
    expect(within(answer).queryByRole('button', { name: 'Continue in a thread' })).toBeNull();
    // The next question is not a follow-up of the withheld ask.
    expect(await input()).not.toHaveAttribute('placeholder', 'Ask a follow-up');
    await user.click(within(answer).getByRole('button', { name: 'Ask again' }));
    await waitFor(() => {
      expect(mockAsks.asks.size).toBe(2);
    });
    expect(mockAsks.writes.at(-1)).toMatchObject({
      path: '/api/v1/asks',
      body: { question: 'Which task is it?' },
    });
    expect(await within(answer).findByText(/is the one/)).toBeVisible();
  });
});

describe('Ask on Home: follow-ups and limits (plan E5)', () => {
  it('a follow-up appends a turn, and after the fifth one the card says "Start a new question"', async () => {
    answering('An answer.');
    const { user } = await home();
    await ask(user, 'Question 1');
    const answer = await card();
    await within(answer).findByText('An answer.');
    for (let n = 2; n <= 6; n += 1) {
      await ask(user, `Question ${String(n)}`);
      await waitFor(() => {
        expect(mockAsk(theAsk())?.turns).toHaveLength(n);
      });
      await waitFor(() => {
        expect(within(answer).getAllByText('An answer.')).toHaveLength(n);
      });
    }
    // One ask: one create and five follow-ups.
    expect(mockAsks.writes.map((w) => w.path)).toEqual([
      '/api/v1/asks',
      ...Array.from({ length: 5 }, () => `/api/v1/asks/${theAsk()}/turns`),
    ]);
    for (let n = 1; n <= 6; n += 1)
      expect(within(answer).getByText(`Question ${String(n)}`)).toBeVisible();
    expect(within(answer).getByText('This question has had five follow-ups.')).toBeVisible();
    // The seventh question cannot be sent.
    await user.type(await input(), 'Question 7');
    expect(within(await box()).getByRole('button', { name: 'Send' })).toBeDisabled();
    await user.click(within(answer).getByRole('button', { name: 'Start a new question' }));
    await waitFor(() => {
      expect(screen.queryByRole('region', { name: 'Answer' })).toBeNull();
    });
  });

  it('a follow-up the server closes (409 ask_closed) offers "Start a new question"', async () => {
    answering('An answer.');
    const { user } = await home();
    await ask(user, 'First question');
    const answer = await card();
    await within(answer).findByText('An answer.');
    server.use(
      http.post('/api/v1/asks/:id/turns', () =>
        problem(409, 'ask_closed', 'This question takes no more follow-ups'),
      ),
    );
    await ask(user, 'A follow-up');
    expect(
      await within(answer).findByText('This question takes no more follow-ups.'),
    ).toBeVisible();
    expect(within(answer).getByText('A follow-up')).toBeVisible();
    // The refused question stays in the box.
    expect(await input()).toHaveValue('A follow-up');
    await user.click(within(answer).getByRole('button', { name: 'Start a new question' }));
    await waitFor(() => {
      expect(screen.queryByRole('region', { name: 'Answer' })).toBeNull();
    });
  });

  it('429 shows when the person can ask again, and keeps the question in the box', async () => {
    // The wait is told in whole seconds and counts from the answer, so the page can be a few seconds
    // late. The hour ends in the middle of a minute, where that does not show.
    const tenMinutesAgo = Math.floor(Date.now() / 60_000) * 60_000 + 30_000 - 10 * 60_000;
    mockAsks.admitted.set(
      MAYA,
      Array.from({ length: 20 }, () => tenMinutesAgo),
    );
    const { user } = await home();
    await ask(user, 'One more question');
    const answer = await card();
    const at = new Intl.DateTimeFormat('en-GB', {
      hour: '2-digit',
      minute: '2-digit',
      hourCycle: 'h23',
      timeZone: 'Europe/Berlin',
    }).format(new Date(tenMinutesAgo + 60 * 60 * 1000));
    expect(
      await within(answer).findByText(
        `You have asked 20 questions in the last hour. You can ask again at ${at}.`,
      ),
    ).toBeVisible();
    expect(await input()).toHaveValue('One more question');
    expect(within(await box()).getByRole('button', { name: 'Send' })).toBeDisabled();
  });
});

describe('Ask on Home: delivery (plan E6)', () => {
  it('a kind-only notice refetches the shown ask', async () => {
    mockAsks.hold = true;
    mockAsks.silent = true;
    const { user } = await home();
    await ask(user, 'Summarize AB-14 and propose a decision');
    const answer = await card();
    // The first step happened on the server, but no notice told the page.
    await waitFor(() => {
      expect(mockAsk(theAsk())?.turns[0]?.steps).toHaveLength(1);
    });
    expect(within(answer).queryByText('Searching A/B tests')).toBeNull();
    // A notice without an id (ADR-0005: an ask has no graph ref).
    act(() => {
      emitNotify('user:me', { kind: 'shell.ask.updated' });
    });
    expect(await within(answer).findByText('Searching A/B tests')).toBeVisible();
  });

  it('a reconnect refetches the shown ask', async () => {
    mockAsks.hold = true;
    mockAsks.silent = true;
    const { user } = await home();
    await ask(user, 'Summarize AB-14 and propose a decision');
    const answer = await card();
    await waitFor(() => {
      expect(mockAsk(theAsk())?.turns[0]?.steps).toHaveLength(1);
    });
    expect(within(answer).queryByText('Searching A/B tests')).toBeNull();
    act(() => {
      emitFrame({ t: 'reconnect', after_ms: 0 });
    });
    expect(
      await within(answer).findByText('Searching A/B tests', {}, { timeout: 4000 }),
    ).toBeVisible();
  });

  it('a turn whose server died shows Try again without a reload (the 150 s read)', async () => {
    mockAsks.hold = true;
    mockAsks.silent = true;
    // The turn started 149.5 s ago: the card reads it again a second after its 150 s.
    mockAsks.startedAgoMs = 149_500;
    const { user } = await home();
    await ask(user, 'Which deals moved this week?');
    const answer = await card();
    expect(within(answer).getByRole('button', { name: 'Stop' })).toBeVisible();
    expect(
      await within(answer).findByText('The answer was interrupted.', {}, { timeout: 4000 }),
    ).toBeVisible();
    expect(within(answer).getByRole('button', { name: 'Try again' })).toBeVisible();
    expect(within(answer).queryByRole('button', { name: 'Stop' })).toBeNull();
  });

  it('while the socket is down and a turn runs, the ask is read every 2 s', async () => {
    mockAsks.hold = true;
    const { user } = await home({ socket: false });
    await ask(user, 'Summarize AB-14 and propose a decision');
    const answer = await card();
    expect(
      await within(answer).findByText('Searching A/B tests', {}, { timeout: 4000 }),
    ).toBeVisible();
    act(() => {
      advanceMockAsk(theAsk());
    });
    expect(await within(answer).findByText('Reading AB-14', {}, { timeout: 4000 })).toBeVisible();
  });
});

describe('Ask on Home: Continue in a thread (plan E7)', () => {
  it('switches the box to Start a thread with the question and the cited pills, and sends nothing', async () => {
    answering('[[AB-14]] ends today; see [[M-41]].', ['AB-14', 'M-41']);
    const { user } = await home();
    await ask(user, 'Summarize AB-14 and propose a decision');
    const answer = await card();
    await within(answer).findByText(/ends today/);
    const threads = mockThreads.writes.length;
    await user.click(await within(answer).findByRole('button', { name: 'Continue in a thread' }));
    const region = await screen.findByRole('region', { name: 'Start a thread' });
    const message = within(region).getByRole('textbox', { name: 'Describe the work' });
    expect(message).toHaveValue('Summarize AB-14 and propose a decision');
    await waitFor(() => {
      expect(message).toHaveFocus();
    });
    expect(within(region).getByRole('button', { name: 'Remove AB-14' })).toBeVisible();
    expect(within(region).getByRole('button', { name: 'Remove M-41' })).toBeVisible();
    // Nothing was sent: no thread, no new question.
    expect(mockThreads.writes.slice(threads).filter((w) => w.method === 'POST')).toEqual([]);
    expect(mockAsks.writes).toHaveLength(1);
    expect(screen.queryByRole('region', { name: 'Answer' })).toBeNull();
  });

  it('is absent when the thread mode is unavailable', async () => {
    asProject([{ id: 'threads', enabled: false }]);
    answering('[[AB-14]] ends today.', ['AB-14']);
    const { user } = await home({ url: '/default' });
    await ask(user, 'Summarize AB-14 and propose a decision');
    const answer = await card();
    await within(answer).findByText(/ends today/);
    expect(within(answer).getByRole('button', { name: 'Copy' })).toBeVisible();
    expect(within(answer).queryByRole('button', { name: 'Continue in a thread' })).toBeNull();
    // Ask is the only mode: no switch, and the short placeholder before an answer.
    expect(screen.queryByRole('group', { name: 'Mode' })).toBeNull();
  });
});
