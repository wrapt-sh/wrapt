import { setModuleApi } from '@/data/module-api';
import { onlineManager } from '@tanstack/react-query';
import { act, cleanup, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { setupServer } from 'msw/node';
import { useEffect } from 'react';
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest';
import { getDataLayer, setDataLayer } from '@/data/current';
import { clearClientState } from '@/data/session';
import { mockAsk, mockAsks, resetMockAsks } from '@/mocks/asks';
import { handlers } from '@/mocks/handlers';
import { resetMockInbox } from '@/mocks/inbox';
import { resetMockState } from '@/mocks/state';
import type {
  LaunchControlsProps,
  LaunchModeSpec,
  ModuleManifest,
  Suggestion,
  SuggestionSourceProps,
} from '@/shell/sdk/manifest';
import { mockBootstrap } from '@/shell/mocks/user';
import { initProjects, resetProjects } from '@/shell/projects/store';
import { signInMock } from '@/shell/states/test-harness';
import { runAxe } from '@/test/axe';
import { fixtureModules } from '@/test/fixtures/modules';
import { createFixtureServices } from '@/test/fixtures/services';
import { renderApp } from '@/test/render-app';

/*
 * The suggestions on Home (E9, E13, HL4; PRD-00
 * SHL-FR-143; mockup `.lp-chips`; Home Focus plan D5): the shell mounts each module's headless
 * `homeSuggestions` source, drops the suggestions whose mode is not available, ranks them, keeps one
 * per ref and shows four, one line each under the box. A chip fills the box; its × hides it until
 * the next day. The sources here are fixtures; the
 * modules' own rules are tested in `src/test/home/`.
 */

const server = setupServer(...handlers);
let signed: ReturnType<typeof signInMock>;

beforeAll(() => {
  server.listen({ onUnhandledFrame: 'error' });
});
afterAll(() => {
  server.close();
});
beforeEach(() => {
  vi.useFakeTimers({ toFake: ['Date'] });
  // 09:00 in Berlin on Tuesday 2026-10-20.
  vi.setSystemTime(new Date('2026-10-20T07:00:00Z'));
  localStorage.clear();
  sessionStorage.clear();
  resetMockState();
  resetMockInbox();
  signed = signInMock();
  setModuleApi(signed.api);
  sent.mockReset();
  clocks.length = 0;
});
afterEach(() => {
  getDataLayer().dispose();
  getDataLayer().queryClient.clear();
  setDataLayer(undefined);
  setModuleApi(undefined);
  server.resetHandlers();
  onlineManager.setOnline(true);
  vi.useRealTimers();
  vi.restoreAllMocks();
  resetMockAsks();
  resetProjects();
});

const sent = vi.fn<(box: { mode: string; text: string; pills: readonly string[] }) => void>();
/** The day each source was told, newest last. */
const clocks: { today: string; timeZone: string }[] = [];

/** A fixture mode whose Send is ready with text or a pill, and records what it would send. */
function mode(id: string, overrides: Partial<LaunchModeSpec> = {}): LaunchModeSpec {
  function Controls({ text, pills, setSubmit }: LaunchControlsProps) {
    useEffect(() => {
      setSubmit({
        ready: text.trim() !== '' || pills.length > 0,
        pending: false,
        send: () => {
          sent({ mode: id, text, pills: pills.map((p) => p.ref) });
        },
      });
      return () => {
        setSubmit(null);
      };
    }, [text, pills, setSubmit]);
    return <p>Chips of {id}</p>;
  }
  return {
    id,
    label: `Mode ${id}`,
    priority: id === 'one' ? 1 : 2,
    inputLabel: `Describe ${id}`,
    placeholder: `Placeholder of ${id}`,
    useAvailability: () => ({ available: true }),
    Controls,
    ...overrides,
  };
}

/** A card of `module` on `ref`, in mode `one` unless told otherwise. */
function card(
  module: string,
  ref: string,
  overrides: Partial<Omit<Suggestion, 'module' | 'ref'>> = {},
): Suggestion {
  // The chip's text is the job unless a case names it.
  const title = overrides.title ?? `Work on ${ref}`;
  return {
    id: ref,
    module,
    ref,
    reason: 'due today',
    title,
    short: title,
    verb: 'Do it',
    rank: 0,
    prefill: { mode: 'one', text: `Do [[${ref}]].`, pills: [{ ref, title: `Title of ${ref}` }] },
    ...overrides,
  };
}

/** A headless source that reports `items` once mounted. */
function source(items: readonly Suggestion[]) {
  return function FixtureSource({ report, today, timeZone }: SuggestionSourceProps) {
    clocks.push({ today, timeZone });
    useEffect(() => {
      report(items);
    }, [report]);
    return null;
  };
}

interface Setup {
  modes?: readonly LaunchModeSpec[];
  sources?: Partial<Record<string, ModuleManifest['homeSuggestions']>>;
  role?: 'member' | 'guest' | 'admin';
  userId?: string;
  /** The server offers Ask (`Bootstrap.ask`), in the Default project (HL6). */
  ask?: boolean;
}

function modulesWith({ modes = [mode('one')], sources = {} }: Setup): readonly ModuleManifest[] {
  return fixtureModules.map((m) => {
    let next: ModuleManifest = m;
    if (m.id === 'threads') next = { ...next, launch: modes };
    const homeSuggestions = sources[m.id];
    if (homeSuggestions) next = { ...next, homeSuggestions };
    return next;
  });
}

async function openHome(setup: Setup = {}) {
  const services = createFixtureServices({
    api: signed.api,
    modules: modulesWith(setup),
    role: setup.role ?? 'member',
    ...(setup.userId === undefined ? {} : { userId: setup.userId }),
  });
  services.bootstrap = {
    ...services.bootstrap,
    user: { ...services.bootstrap.user, timezone: 'Europe/Berlin' },
    preferences: { ...services.bootstrap.preferences, time_zone: null },
    ...(setup.ask ? { ask: { available: true, reason: null } } : {}),
  };
  if (setup.ask)
    initProjects({
      ...mockBootstrap,
      isolation: false,
      projects: [
        { id: 'p-default', slug: 'default', name: 'Default', role: 'member', modules: [] },
      ],
    });
  const view = await renderApp('/', { services });
  return { ...view, user: userEvent.setup() };
}

const region = () => screen.findByRole('group', { name: 'Suggested for you' });
const queryRegion = () => screen.queryByRole('group', { name: 'Suggested for you' });
/** The chips, in order. */
const chipsOf = (list: HTMLElement) => [...list.querySelectorAll<HTMLElement>('.lp-chip')];
/** The chips in order, each as "<short> · <why> | <job>" (the job is the chip's tooltip). */
async function cards(): Promise<string[]> {
  return chipsOf(await region()).map((chip) => {
    const button = chip.querySelector<HTMLElement>('[data-suggestion-fill]');
    const short = button?.querySelector('.lp-ell')?.textContent ?? '';
    const why = button?.querySelector('.lp-chip-w')?.textContent;
    const job = (button?.getAttribute('title') ?? '').replace(
      /\. Fills the box; you send it\.$/,
      '',
    );
    return `${why ? `${short} · ${why}` : short} | ${job}`;
  });
}
const firstChip = async () => chipsOf(await region())[0] as HTMLElement;

describe('Suggested for you: which cards (SHL-FR-143, plan E9)', () => {
  it('shows at most four chips by rank, one per ref, each with its icon, the job in a few words and why now', async () => {
    await openHome({
      sources: {
        tasks: source([
          card('tasks', 'T-224', {
            title: 'Start a thread on Ship the pricing page',
            short: 'Start on T-224',
          }),
          card('tasks', 'T-225', {
            reason: 'overdue',
            title: 'Start a thread on Fix the export',
            short: 'Start on T-225',
          }),
        ]),
        meetings: source([
          card('meetings', 'M-41', {
            reason: '',
            rank: 3,
            title: 'Turn the 3 open action items of Growth sync into tasks',
          }),
        ]),
        threads: source([
          card('threads', 'TH-18', { reason: 'failed 2 h ago', rank: 2, title: 'Pick up TH-18' }),
          // The same subject as a Tasks card: one card per ref, the better-ranked one wins.
          card('threads', 'T-224', { id: 'other', rank: 1, title: 'A second card on T-224' }),
        ]),
        crm: source([
          card('crm', 'D-31', { rank: 1, title: 'Prepare the next step for Kestrel Robotics' }),
        ]),
      },
    });
    await waitFor(async () => {
      expect(await cards()).toHaveLength(4);
    });
    expect(await cards()).toEqual([
      'Start on T-224 · due today | Start a thread on Ship the pricing page',
      'Start on T-225 · overdue | Start a thread on Fix the export',
      'Prepare the next step for Kestrel Robotics · due today | Prepare the next step for Kestrel Robotics',
      'Pick up TH-18 · failed 2 h ago | Pick up TH-18',
    ]);
    for (const chip of chipsOf(await region()))
      expect(chip.querySelector('.lp-chip-b > svg[data-slot="icon"]')).not.toBeNull();
    expect(
      within(await firstChip()).getByRole('button', {
        name: 'Hide “Start on T-224” until tomorrow',
      }),
    ).toHaveClass('lp-x');
  });

  it('shows the job alone when a suggestion has no reason', async () => {
    await openHome({
      sources: {
        meetings: source([card('meetings', 'M-41', { reason: '', title: 'Turn it into tasks' })]),
      },
    });
    await waitFor(async () => {
      expect(await cards()).toEqual(['Turn it into tasks | Turn it into tasks']);
    });
  });

  it("tells each source the person's day in their time zone", async () => {
    // 23:30 UTC is already Wednesday in Berlin.
    vi.setSystemTime(new Date('2026-10-20T23:30:00Z'));
    await openHome({ sources: { tasks: source([card('tasks', 'T-1')]) } });
    await region();
    expect(clocks.at(-1)).toEqual({ today: '2026-10-21', timeZone: 'Europe/Berlin' });
  });

  it('moves to the next day while Home stays open, and a card hidden yesterday comes back', async () => {
    // 23:00 in Berlin.
    vi.setSystemTime(new Date('2026-10-20T21:00:00Z'));
    const { user } = await openHome({ sources: { tasks: source([card('tasks', 'T-1')]) } });
    await user.click(within(await firstChip()).getByRole('button', { name: /^Hide “/ }));
    await waitFor(() => {
      expect(queryRegion()).toBeNull();
    });
    expect(clocks.at(-1)?.today).toBe('2026-10-20');
    // 00:30 the next day; the page comes back to the front.
    vi.setSystemTime(new Date('2026-10-20T22:30:00Z'));
    act(() => {
      document.dispatchEvent(new Event('visibilitychange'));
    });
    await waitFor(() => {
      expect(clocks.at(-1)?.today).toBe('2026-10-21');
    });
    expect(await cards()).toEqual(['Work on T-1 · due today | Work on T-1']);
  });

  it('leaves out the cards whose mode is not available, such as Ask where the server does not offer it', async () => {
    await openHome({
      modes: [mode('one'), mode('two', { useAvailability: () => ({ available: false }) })],
      sources: {
        tasks: source([
          card('tasks', 'T-1'),
          card('tasks', 'T-2', { prefill: { mode: 'two', text: 'x', pills: [] } }),
          card('tasks', 'T-3', { prefill: { mode: 'ask', text: 'x', pills: [] } }),
        ]),
        // An unavailable card does not take the ref from an available one.
        crm: source([card('crm', 'T-1', { prefill: { mode: 'two', text: 'x', pills: [] } })]),
      },
    });
    await waitFor(async () => {
      expect(await cards()).toEqual(['Work on T-1 · due today | Work on T-1']);
    });
  });

  it('hides the section, and mounts no source, when no mode is available', async () => {
    const mounted = vi.fn();
    function Watched({ report }: SuggestionSourceProps) {
      mounted();
      useEffect(() => {
        report([card('tasks', 'T-1')]);
      }, [report]);
      return null;
    }
    await openHome({
      modes: [mode('one', { useAvailability: () => ({ available: false }) })],
      sources: { tasks: Watched },
    });
    await screen.findByRole('button', { name: /^Needs you/ });
    expect(queryRegion()).toBeNull();
    expect(mounted).not.toHaveBeenCalled();
  });

  it('is absent when no source has a card', async () => {
    await openHome({ sources: { tasks: source([]) } });
    await screen.findByRole('button', { name: /^Needs you/ });
    await act(async () => {
      await Promise.resolve();
    });
    expect(queryRegion()).toBeNull();
  });

  it('keeps the other cards when a source fails', async () => {
    vi.spyOn(console, 'error').mockImplementation(() => undefined);
    function Broken(): null {
      throw new Error('Fixture source failure');
    }
    await openHome({
      sources: { tasks: Broken, crm: source([card('crm', 'D-31', { title: 'Prepare' })]) },
    });
    await waitFor(async () => {
      expect(await cards()).toEqual(['Prepare · due today | Prepare']);
    });
    expect(screen.queryByText("Couldn't load the suggestions")).toBeNull();
  });
});

describe('Suggested for you: when the sources fail (SHL-FR-100, plan E13)', () => {
  it('offers Retry when no card could be read, and reads again', async () => {
    vi.spyOn(console, 'error').mockImplementation(() => undefined);
    let fail = true;
    function Flaky({ report }: SuggestionSourceProps) {
      if (fail) throw new Error('Fixture source failure');
      useEffect(() => {
        report([card('tasks', 'T-1', { title: 'Back again' })]);
      }, [report]);
      return null;
    }
    const { user } = await openHome({ sources: { tasks: Flaky } });
    const line = (await screen.findByText("Couldn't load the suggestions")).closest<HTMLElement>(
      '.lp-chips-error',
    ) as HTMLElement;
    expect(line).toHaveAttribute('role', 'status');
    fail = false;
    await user.click(within(line).getByRole('button', { name: 'Retry' }));
    await waitFor(async () => {
      expect(await cards()).toEqual(['Back again · due today | Back again']);
    });
    expect(screen.queryByText("Couldn't load the suggestions")).toBeNull();
  });

  it('shows the cards it has, without an error, when only some sources fail', async () => {
    vi.spyOn(console, 'error').mockImplementation(() => undefined);
    function Broken(): null {
      throw new Error('Fixture source failure');
    }
    await openHome({ sources: { tasks: Broken, crm: source([card('crm', 'D-31')]) } });
    await waitFor(async () => {
      expect(await cards()).toHaveLength(1);
    });
    expect(screen.queryByText("Couldn't load the suggestions")).toBeNull();
  });
});

describe('Suggested for you: a card fills the box (SHL-FR-143)', () => {
  it('puts its mode, text and pills in the box, focuses it and sends nothing', async () => {
    const { user } = await openHome({
      modes: [mode('one'), mode('two')],
      sources: {
        crm: source([
          card('crm', 'D-31', {
            title: 'Prepare the next step for Kestrel Robotics',
            prefill: {
              mode: 'two',
              text: 'Prepare the next step on [[D-31]]: [[T-9]].',
              pills: [{ ref: 'D-31', title: 'Kestrel Robotics' }],
            },
          }),
        ]),
      },
    });
    const box = await screen.findByRole('region', { name: 'Mode one' });
    await user.type(within(box).getByRole('textbox', { name: 'Describe one' }), 'Old draft');
    await user.click(
      await screen.findByRole('button', { name: /^Prepare the next step for Kestrel Robotics/ }),
    );
    const filled = await screen.findByRole('region', { name: 'Mode two' });
    const input = within(filled).getByRole('textbox', { name: 'Describe two' });
    expect(input).toHaveValue('Prepare the next step on [[D-31]]: [[T-9]].');
    expect(input).toHaveFocus();
    const pill = within(filled).getByText('D-31').closest('[data-pill]') as HTMLElement;
    expect(within(pill).getByText('Kestrel Robotics')).toBeVisible();
    expect(
      within(screen.getByRole('group', { name: 'Mode' }))
        .getAllByRole('button', { pressed: true })
        .map((b) => b.textContent),
    ).toEqual(['Mode two']);
    expect(sent).not.toHaveBeenCalled();
    // The person sends it.
    await user.click(within(filled).getByRole('button', { name: 'Send' }));
    expect(sent).toHaveBeenCalledWith({
      mode: 'two',
      text: 'Prepare the next step on [[D-31]]: [[T-9]].',
      pills: ['D-31'],
    });
  });

  it('closes an open list and gives the box the focus (mockup `lp-card`)', async () => {
    const { user } = await openHome({
      sources: { tasks: source([card('tasks', 'T-1', { title: 'Start on T-1' })]) },
    });
    await region();
    // A list stands in the place of the chips; its suggestion row fills the box the same way.
    const word = await screen.findByRole('button', { name: /^Live now/ });
    await user.click(word);
    expect(queryRegion()).toBeNull();
    await user.click(word);
    await user.click(await screen.findByRole('button', { name: /^Start on T-1/ }));
    expect(await screen.findByRole('textbox', { name: 'Describe one' })).toHaveFocus();
    expect(screen.queryByRole('region', { name: 'Live now' })).toBeNull();
  });

  it('leaves the line while its ref is a pill in the box, and comes back when the pill goes', async () => {
    const { user } = await openHome({
      sources: {
        tasks: source([
          card('tasks', 'T-1', {
            prefill: { mode: 'one', text: 'x', pills: [{ ref: 'T-1', title: 'One' }] },
          }),
          card('tasks', 'T-2'),
        ]),
      },
    });
    await user.click(await screen.findByRole('button', { name: /^Work on T-1/ }));
    await waitFor(async () => {
      expect((await cards()).map((c) => c.split(' | ')[1])).toEqual(['Work on T-2']);
    });
    await user.click(screen.getByRole('button', { name: 'Remove T-1' }));
    await waitFor(async () => {
      expect((await cards()).map((c) => c.split(' | ')[1])).toEqual(['Work on T-1', 'Work on T-2']);
    });
  });

  it('does not remember the mode a card chose', async () => {
    const { user } = await openHome({
      modes: [mode('one'), mode('two')],
      sources: {
        tasks: source([card('tasks', 'T-1', { prefill: { mode: 'two', text: 'x', pills: [] } })]),
      },
    });
    await user.click(await screen.findByRole('button', { name: /^Work on T-1/ }));
    await screen.findByRole('region', { name: 'Mode two' });
    expect(localStorage.getItem('wrapt.home.mode')).toBeNull();
  });
});

describe('Suggested for you: Ask cards (HL6)', () => {
  const askCard = card('ab', 'AB-14', {
    title: 'Summarize AB-14 and propose a decision',
    prefill: {
      mode: 'ask',
      text: 'Summarize [[AB-14]] and propose a decision.',
      pills: [{ ref: 'AB-14', title: 'Pricing page: annual billing as the default' }],
    },
  });

  it('shows an Ask card where the server offers Ask, and the card fills the Ask box', async () => {
    const { user } = await openHome({ ask: true, sources: { ab: source([askCard]) } });
    await user.click(
      await screen.findByRole('button', { name: /^Summarize AB-14 and propose a decision/ }),
    );
    const box = await screen.findByRole('region', { name: 'Ask' });
    const input = within(box).getByRole('textbox', { name: 'Ask a question' });
    expect(input).toHaveValue('Summarize [[AB-14]] and propose a decision.');
    expect(input).toHaveFocus();
    expect(within(box).getByText('AB-14')).toBeVisible();
  });

  it('puts the answer shown away: the card starts a new question, not a follow-up', async () => {
    mockAsks.stepMs = 5;
    mockAsks.script = () => ({ steps: [], outcome: 'answered', answer: 'An earlier answer.' });
    const { user } = await openHome({ ask: true, sources: { ab: source([askCard]) } });
    const input = await screen.findByRole('textbox', { name: 'Ask a question' });
    await user.type(input, 'An earlier question{Enter}');
    const answer = await screen.findByRole('region', { name: 'Answer' });
    await within(answer).findByText('An earlier answer.', {}, { timeout: 4000 });
    expect(input).toHaveAttribute('placeholder', 'Ask a follow-up');
    await user.click(
      await screen.findByRole('button', { name: /^Summarize AB-14 and propose a decision/ }),
    );
    expect(screen.queryByRole('region', { name: 'Answer' })).toBeNull();
    expect(await screen.findByRole('textbox', { name: 'Ask a question' })).not.toHaveAttribute(
      'placeholder',
      'Ask a follow-up',
    );
  });

  /** The ask the mock server made last. */
  const lastAsk = () => {
    const id = [...mockAsks.asks.keys()].at(-1);
    if (id === undefined) throw new Error('no ask was created');
    return id;
  };

  it('stops a running answer it puts away, so the card can be asked at once', async () => {
    mockAsks.hold = true;
    const { user } = await openHome({ ask: true, sources: { ab: source([askCard]) } });
    await user.type(
      await screen.findByRole('textbox', { name: 'Ask a question' }),
      'A running question{Enter}',
    );
    const answer = await screen.findByRole('region', { name: 'Answer' });
    await within(answer).findByRole('button', { name: 'Stop' });
    const first = lastAsk();
    await user.click(
      await screen.findByRole('button', { name: /^Summarize AB-14 and propose a decision/ }),
    );
    expect(screen.queryByRole('region', { name: 'Answer' })).toBeNull();
    // The hidden turn was stopped on the server: nothing runs on that nobody can see.
    await waitFor(() => {
      expect(mockAsk(first)?.turns[0]?.state).toBe('canceled');
    });
    // So the card's question is taken, not refused with 409 ask_running.
    mockAsks.hold = false;
    mockAsks.stepMs = 5;
    await user.click(
      within(await screen.findByRole('region', { name: 'Ask' })).getByRole('button', {
        name: 'Send',
      }),
    );
    await waitFor(() => {
      expect(mockAsks.asks.size).toBe(2);
    });
    expect(screen.queryByText(/still being answered/)).toBeNull();
  });

  it('a question still being sent when a card is chosen neither comes back nor clears the card', async () => {
    // The 202 of the question arrives after the person chose a card.
    mockAsks.acceptDelayMs = 400;
    const { user } = await openHome({ ask: true, sources: { ab: source([askCard]) } });
    const input = await screen.findByRole('textbox', { name: 'Ask a question' });
    await user.type(input, 'A slow question{Enter}');
    await waitFor(() => {
      expect(mockAsks.asks.size).toBe(1);
    });
    await user.click(
      await screen.findByRole('button', { name: /^Summarize AB-14 and propose a decision/ }),
    );
    const filled = screen.getByRole('textbox', { name: 'Ask a question' });
    expect(filled).toHaveValue('Summarize [[AB-14]] and propose a decision.');
    // The late answer to the old question is not shown, and the card's text stays in the box.
    await waitFor(() => {
      expect(mockAsk(lastAsk())?.turns[0]?.state).toBe('canceled');
    });
    await new Promise((resolve) => setTimeout(resolve, 200));
    expect(screen.queryByRole('region', { name: 'Answer' })).toBeNull();
    expect(screen.getByRole('textbox', { name: 'Ask a question' })).toHaveValue(
      'Summarize [[AB-14]] and propose a decision.',
    );
  });
});

describe('Suggested for you: dismissing a card (SHL-FR-143, plan E13)', () => {
  const four = () =>
    source([
      card('tasks', 'T-1'),
      card('tasks', 'T-2'),
      card('tasks', 'T-3'),
      card('tasks', 'T-4'),
      card('tasks', 'T-5', { rank: 1 }),
    ]);

  it('hides the card until the next day, and the next card takes its place', async () => {
    const { user } = await openHome({ sources: { tasks: four() } });
    await waitFor(async () => {
      expect(await cards()).toHaveLength(4);
    });
    await user.click(within(await firstChip()).getByRole('button', { name: /^Hide “/ }));
    await waitFor(async () => {
      expect((await cards()).map((c) => c.split(' | ')[1])).toEqual([
        'Work on T-2',
        'Work on T-3',
        'Work on T-4',
        'Work on T-5',
      ]);
    });
    expect(JSON.parse(localStorage.getItem('wrapt.home.dismissed') ?? 'null')).toEqual({
      user: 'u-member',
      items: [{ id: 'tasks:T-1', until: '2026-10-21' }],
    });
    // The focus is on the next chip, never on the page (mockup `lpAfterDismiss`).
    await waitFor(() => {
      expect(document.activeElement?.closest('.lp-chip')).not.toBeNull();
    });

    // Later the same day, Home opened again: still hidden.
    cleanup();
    getDataLayer().dispose();
    setDataLayer(undefined);
    vi.setSystemTime(new Date('2026-10-20T21:59:00Z'));
    await openHome({ sources: { tasks: four() } });
    await waitFor(async () => {
      expect((await cards())[0]).toContain('Work on T-2');
    });

    // The next day in Berlin: back.
    cleanup();
    getDataLayer().dispose();
    setDataLayer(undefined);
    vi.setSystemTime(new Date('2026-10-20T22:00:00Z'));
    await openHome({ sources: { tasks: four() } });
    await waitFor(async () => {
      expect((await cards())[0]).toContain('Work on T-1');
    });
  });

  it("ignores another person's dismissals and forgets them at sign-out", async () => {
    localStorage.setItem(
      'wrapt.home.dismissed',
      JSON.stringify({ user: 'someone-else', items: [{ id: 'tasks:T-1', until: '2026-10-21' }] }),
    );
    const { user } = await openHome({ sources: { tasks: four() } });
    await waitFor(async () => {
      expect((await cards())[0]).toContain('Work on T-1');
    });
    await user.click(within(await firstChip()).getByRole('button', { name: /^Hide “/ }));
    expect(JSON.parse(localStorage.getItem('wrapt.home.dismissed') ?? 'null')).toEqual({
      user: 'u-member',
      items: [{ id: 'tasks:T-1', until: '2026-10-21' }],
    });
    await clearClientState();
    expect(localStorage.getItem('wrapt.home.dismissed')).toBeNull();
  });

  it('keys a dismissal by module and id', async () => {
    localStorage.setItem(
      'wrapt.home.dismissed',
      JSON.stringify({ user: 'u-member', items: [{ id: 'crm:T-1', until: '2026-10-21' }] }),
    );
    await openHome({ sources: { tasks: four() } });
    await waitFor(async () => {
      expect((await cards())[0]).toContain('Work on T-1');
    });
  });

  it('never writes a dismissal for a guest, but hides the card while Home is open', async () => {
    const { user } = await openHome({ role: 'guest', sources: { tasks: four() } });
    await waitFor(async () => {
      expect(await cards()).toHaveLength(4);
    });
    await user.click(within(await firstChip()).getByRole('button', { name: /^Hide “/ }));
    await waitFor(async () => {
      expect((await cards())[0]).toContain('Work on T-2');
    });
    expect(localStorage.getItem('wrapt.home.dismissed')).toBeNull();
  });
});

describe('Suggested for you: layout (Home Focus plan D5)', () => {
  it('puts the chips on one line under the box, before the row of words', async () => {
    const { container } = await openHome({
      sources: { tasks: source([card('tasks', 'T-1'), card('tasks', 'T-2')]) },
    });
    const line = await region();
    expect(line).toHaveClass('lp-chips');
    const box = await screen.findByRole('region', { name: 'Mode one' });
    const words = container.querySelector('.lp-words') as HTMLElement;
    expect(box.compareDocumentPosition(line) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
    expect(line.compareDocumentPosition(words) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
    expect(await runAxe(line)).toEqual([]);
  });

  it('focuses the box after the last chip goes', async () => {
    const { user } = await openHome({ sources: { tasks: source([card('tasks', 'T-1')]) } });
    await user.click(within(await firstChip()).getByRole('button', { name: /^Hide “/ }));
    await waitFor(() => {
      expect(screen.getByRole('textbox', { name: 'Describe one' })).toHaveFocus();
    });
  });
});
