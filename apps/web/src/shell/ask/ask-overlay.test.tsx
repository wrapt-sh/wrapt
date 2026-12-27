import { screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import { clearClientState } from '@/data/session';
import { mockAsks, resetMockAsks, withholdMockAsk } from '@/mocks/asks';
import { mockThreads } from '@/mocks/threads';
import { mockBootstrap } from '@/shell/mocks/user';
import { usePaletteStore } from '@/shell/palette/store';
import { initProjects, resetProjects } from '@/shell/projects/store';
import { open, server, setupThreadsWorld, startRealtime } from '@/test/threads/harness';
import { useAskOverlayStore } from './overlay-store';

/*
 * ⌘J and the ⌘K Ask row (HL7 and E14; ADR-0026's
 * amendment; PRD-00 SHL-FR-147, SHL-FR-16; mockup `lpAskOverlay`, `lpOpenAsk`): Ask from anywhere,
 * in a dialog, over the real route tree, the `/asks` mock and the mock socket. Fictional data only.
 */
setupThreadsWorld();

const ASK_ON = { ask: { available: true, reason: null } };
/** T-205 as the shell's mock resolver answers it (`shell/mocks/fixtures.ts`). */
const TITLE_205 = 'Quality Check: list failing tests in the PR comment';
const ASK_OFF = { ask: { available: false, reason: 'not_configured' } };

beforeEach(() => {
  resetMockAsks();
  initProjects({
    ...mockBootstrap,
    isolation: false,
    projects: [{ id: 'p-default', slug: 'default', name: 'Default', role: 'member', modules: [] }],
  });
});
afterEach(async () => {
  // The overlay and the palette are app-wide stores: a test that ends with one open must not leak it.
  useAskOverlayStore.getState().closeAsk();
  usePaletteStore.getState().closePalette();
  resetMockAsks();
  server.resetHandlers();
  await clearClientState();
  resetProjects();
});

async function at(url: string, options: { ask?: boolean; platform?: 'mac' | 'other' } = {}) {
  startRealtime();
  const view = await open(url, undefined, {
    bootstrap: options.ask === false ? ASK_OFF : ASK_ON,
    ...(options.platform ? { platform: options.platform } : {}),
  });
  return { ...view, user: userEvent.setup() };
}

const overlay = () => screen.findByRole('dialog', { name: 'Ask' });
const overlayInput = async () =>
  within(await overlay()).findByRole('textbox', { name: 'Ask a question' });
const pressCmdJ = (user: ReturnType<typeof userEvent.setup>) => user.keyboard('{Meta>}j{/Meta}');

/** An answer the script gives at once. */
function answering(answer: string, citations: readonly string[] = []) {
  mockAsks.stepMs = 5;
  mockAsks.script = () => ({
    steps: [{ tool: 'search.query', label: 'Searching company records' }],
    outcome: 'answered',
    answer,
    citations,
  });
}

/** Lets pending timers, effects and key handlers run, for "nothing happened" checks. */
const settle = () =>
  new Promise((resolve) => {
    setTimeout(resolve, 50);
  });

describe('⌘J opens Ask from anywhere (plan E14)', () => {
  it('opens from a text field, with the Ask box focused and empty', async () => {
    const { user } = await at('/tasks');
    const filter = await screen.findByRole('textbox', { name: 'Filter tasks' });
    await user.click(filter);
    await user.keyboard('north');
    await pressCmdJ(user);
    const dialog = await overlay();
    expect(
      within(dialog).getByText('Answers come from what you can open in Wrapt, with their sources.'),
    ).toBeVisible();
    const input = await overlayInput();
    await waitFor(() => {
      expect(input).toHaveFocus();
    });
    expect(input).toHaveValue('');
    // The overlay has only Ask: no mode switch, no entity pill on a list page.
    expect(within(dialog).queryByRole('group', { name: 'Mode' })).toBeNull();
    expect(within(dialog).queryByRole('button', { name: /^Remove / })).toBeNull();
    // The filter kept what was typed: the key press did not reach it.
    expect(filter).toHaveValue('north');
    // Home's look (Home Focus D11): the dialog, its header and the box carry the mockup's classes.
    expect(dialog).toHaveClass('lp-ov');
    expect(dialog.querySelector('.modal-h')).not.toBeNull();
    expect(dialog.querySelector('.panel.lp-box')).not.toBeNull();
  });

  it('opens on an entity page with that entity as a pill, which the question sends as context', async () => {
    answering('It is on track.');
    const { user } = await at('/tasks/T-205');
    await screen.findByRole('heading', { name: 'Simplify pricing page layout' });
    await pressCmdJ(user);
    const dialog = await overlay();
    expect(await within(dialog).findByRole('button', { name: 'Remove T-205' })).toBeVisible();
    // The pill's title is the person's own resolution of the ref (the shell's mock resolver).
    expect(await within(dialog).findByText(TITLE_205)).toBeVisible();
    await user.type(await overlayInput(), 'Where does this stand?');
    await user.click(within(dialog).getByRole('button', { name: 'Send' }));
    // The answer shows in place, in the dialog.
    expect(await within(dialog).findByText('It is on track.', {}, { timeout: 3000 })).toBeVisible();
    expect(mockAsks.writes[0]).toMatchObject({
      path: '/api/v1/asks',
      body: { question: 'Where does this stand?', context: ['T-205'], project: 'default' },
    });
  });

  it('drops the pill of an entity the person cannot read', async () => {
    const { user } = await at('/tasks/T-3');
    await screen.findByRole('heading', { name: 'Follow up with Northstar' });
    await pressCmdJ(user);
    const dialog = await overlay();
    // T-3 does not resolve for her in the shell's mock resolver: no pill, so nothing refused.
    await waitFor(() => {
      expect(within(dialog).queryByRole('button', { name: 'Remove T-3' })).toBeNull();
    });
  });

  it('with a peek open, opens with the peek’s entity as the pill, and the peek stays', async () => {
    const { user, router } = await at('/threads/TH-1?peek=T-205');
    const peek = await waitFor(() => {
      const el = document.querySelector('[data-slot="drawer-content"]');
      if (!el) throw new Error('the peek is not open yet');
      return el;
    });
    await pressCmdJ(user);
    const dialog = await overlay();
    expect(await within(dialog).findByRole('button', { name: 'Remove T-205' })).toBeVisible();
    expect(await within(dialog).findByText(TITLE_205)).toBeVisible();
    // The page's own entity (TH-1, which resolves) is not the pill: the peek's is.
    expect(within(dialog).queryByRole('button', { name: 'Remove TH-1' })).toBeNull();
    expect(peek).toBeInTheDocument();
    // The task's own title arrives in the peek after ⌘J (a lazy part): it leaves the focus in Ask.
    await waitFor(() => {
      expect(peek.querySelector('[data-slot="drawer-title"]')).toHaveTextContent(
        'Simplify pricing page layout',
      );
    });
    await settle();
    expect(await overlayInput()).toHaveFocus();
    await user.keyboard('{Escape}');
    await waitFor(() => {
      expect(screen.queryByRole('dialog', { name: 'Ask' })).toBeNull();
    });
    await settle();
    // Esc closed Ask alone: the peek is still open.
    expect((router.state.location.search as { peek?: string }).peek).toBe('T-205');
    expect(peek).toBeInTheDocument();
  });

  it('with a peek open, Esc with the focus nowhere still closes Ask alone', async () => {
    answering('An answer.');
    const { user, router } = await at('/threads/TH-1?peek=T-205');
    await waitFor(() => {
      if (!document.querySelector('[data-slot="drawer-content"]')) throw new Error('no peek yet');
    });
    await pressCmdJ(user);
    const dialog = await overlay();
    await user.type(await overlayInput(), 'Where does this stand?');
    await user.click(within(dialog).getByRole('button', { name: 'Send' }));
    // Send puts the focus back in the box (mockup `lp-send`).
    await waitFor(async () => {
      expect(await overlayInput()).toHaveFocus();
    });
    await within(dialog).findByText('An answer.', {}, { timeout: 3000 });
    // The focus falls out of the dialog (a button that went away).
    (document.activeElement as HTMLElement | null)?.blur();
    expect(document.activeElement).toBe(document.body);
    await user.keyboard('{Escape}');
    await waitFor(() => {
      expect(screen.queryByRole('dialog', { name: 'Ask' })).toBeNull();
    });
    await settle();
    expect((router.state.location.search as { peek?: string }).peek).toBe('T-205');
    expect(document.querySelector('[data-slot="drawer-content"]')).not.toBeNull();
  });

  it('with the palette open, closes the palette and carries its query', async () => {
    const { user } = await at('/tasks');
    await screen.findByRole('textbox', { name: 'Filter tasks' });
    await user.keyboard('{Meta>}k{/Meta}');
    const palette = await screen.findByRole('dialog', { name: 'Command palette' });
    await user.type(
      within(palette).getByRole('combobox', { name: 'Search or run a command' }),
      'northstar renewal',
    );
    await pressCmdJ(user);
    const input = await overlayInput();
    expect(input).toHaveValue('northstar renewal');
    await waitFor(() => {
      expect(screen.queryByRole('dialog', { name: 'Command palette' })).toBeNull();
    });
    await waitFor(() => {
      expect(input).toHaveFocus();
    });
  });

  it('Esc closes it and returns the focus to where it was; ⌘J again closes it too', async () => {
    const { user } = await at('/tasks');
    const filter = await screen.findByRole('textbox', { name: 'Filter tasks' });
    await user.click(filter);
    await pressCmdJ(user);
    await waitFor(async () => {
      expect(await overlayInput()).toHaveFocus();
    });
    await user.keyboard('{Escape}');
    await waitFor(() => {
      expect(screen.queryByRole('dialog', { name: 'Ask' })).toBeNull();
    });
    await waitFor(() => {
      expect(filter).toHaveFocus();
    });

    // ⌘J toggles: from inside the overlay it closes it.
    await pressCmdJ(user);
    await overlayInput();
    await pressCmdJ(user);
    await waitFor(() => {
      expect(screen.queryByRole('dialog', { name: 'Ask' })).toBeNull();
    });
  });

  it('lists the last questions; a recent question opens its answer, with its context', async () => {
    answering('The pricing test ends today.');
    const { user, router } = await at('/tasks/T-205');
    await screen.findByRole('heading', { name: 'Simplify pricing page layout' });
    await pressCmdJ(user);
    let dialog = await overlay();
    // No question yet: no list.
    expect(within(dialog).queryByRole('region', { name: 'Recent questions' })).toBeNull();
    await within(dialog).findByText(TITLE_205);
    await user.type(await overlayInput(), 'When does the pricing test end?');
    await user.click(within(dialog).getByRole('button', { name: 'Send' }));
    await within(dialog).findByText('The pricing test ends today.', {}, { timeout: 3000 });
    await user.keyboard('{Escape}');
    await waitFor(() => {
      expect(screen.queryByRole('dialog', { name: 'Ask' })).toBeNull();
    });

    // Opened again on a list page: a fresh box with no pill, and the question in the list.
    await router.navigate({ to: '/tasks' } as never);
    await screen.findByRole('textbox', { name: 'Filter tasks' });
    await pressCmdJ(user);
    dialog = await overlay();
    expect(await overlayInput()).toHaveValue('');
    expect(within(dialog).queryByRole('region', { name: 'Answer' })).toBeNull();
    expect(within(dialog).queryByRole('button', { name: 'Remove T-205' })).toBeNull();
    const recent = await within(dialog).findByRole('region', { name: 'Recent questions' });
    const row = await within(recent).findByRole('button', {
      name: /When does the pricing test end\?\s*now/,
    });
    expect(mockAsks.writes).toHaveLength(1);
    await user.click(row);
    const answer = await within(dialog).findByRole('region', { name: 'Answer' });
    expect(await within(answer).findByText('The pricing test ends today.')).toBeVisible();
    // Opening it asked nothing again, and the list makes way for the answer.
    expect(mockAsks.writes).toHaveLength(1);
    expect(within(dialog).queryByRole('region', { name: 'Recent questions' })).toBeNull();
    expect(await overlayInput()).toHaveAttribute('placeholder', 'Ask a follow-up');
    // Its context is the box's pills again, so a follow-up carries it.
    expect(await within(dialog).findByRole('button', { name: 'Remove T-205' })).toBeVisible();
    expect(await within(dialog).findByText(TITLE_205)).toBeVisible();
  });

  it('a recent question is read again as it opens, not shown from what was cached', async () => {
    answering('The pricing test ends today.', ['T-205']);
    const { user } = await at('/tasks');
    await screen.findByRole('textbox', { name: 'Filter tasks' });
    await pressCmdJ(user);
    let dialog = await overlay();
    await user.type(await overlayInput(), 'When does the pricing test end?');
    await user.click(within(dialog).getByRole('button', { name: 'Send' }));
    await within(dialog).findByText('The pricing test ends today.', {}, { timeout: 3000 });
    await user.keyboard('{Escape}');
    await waitFor(() => {
      expect(screen.queryByRole('dialog', { name: 'Ask' })).toBeNull();
    });
    // While it is put away, her access changes: the server withholds the answer now.
    const id = [...mockAsks.asks.keys()].at(-1) ?? '';
    withholdMockAsk(id);

    await pressCmdJ(user);
    dialog = await overlay();
    const recent = await within(dialog).findByRole('region', { name: 'Recent questions' });
    await user.click(
      await within(recent).findByRole('button', { name: /When does the pricing test end\?/ }),
    );
    const answer = await within(dialog).findByRole('region', { name: 'Answer' });
    expect(
      await within(answer).findByText('Your access changed since this answer; ask again.'),
    ).toBeVisible();
    expect(within(answer).queryByText('The pricing test ends today.')).toBeNull();
  });

  it('a citation’s peek closes Ask and takes the focus', async () => {
    answering('Start from [[T-205]].', ['T-205']);
    const { user, router } = await at('/tasks');
    await screen.findByRole('textbox', { name: 'Filter tasks' });
    await pressCmdJ(user);
    const dialog = await overlay();
    await user.type(await overlayInput(), 'Where do I start?');
    await user.click(within(dialog).getByRole('button', { name: 'Send' }));
    const answer = await within(dialog).findByRole('region', { name: 'Answer' });
    await within(answer).findByText(/Start from/, {}, { timeout: 3000 });
    const chip = await waitFor(() => {
      const el = answer.querySelector<HTMLElement>('[data-ask-answer] a[data-ref="T-205"]');
      if (!el) throw new Error('no chip yet');
      return el;
    });
    await user.click(chip);
    await waitFor(() => {
      expect(screen.queryByRole('dialog', { name: 'Ask' })).toBeNull();
    });
    expect((router.state.location.search as { peek?: string }).peek).toBe('T-205');
    await waitFor(() => {
      const peek = document.querySelector('[data-slot="drawer-content"]');
      expect(peek?.contains(document.activeElement)).toBe(true);
    });
  });

  it('Shift-click on a citation opens its page, closes Ask and focuses the view', async () => {
    answering('Start from [[T-205]].', ['T-205']);
    const { user, router } = await at('/tasks');
    await screen.findByRole('textbox', { name: 'Filter tasks' });
    await pressCmdJ(user);
    const dialog = await overlay();
    await user.type(await overlayInput(), 'Where do I start?');
    await user.click(within(dialog).getByRole('button', { name: 'Send' }));
    const answer = await within(dialog).findByRole('region', { name: 'Answer' });
    await within(answer).findByText(/Start from/, {}, { timeout: 3000 });
    const chip = await waitFor(() => {
      const el = answer.querySelector<HTMLElement>('[data-ask-answer] a[data-ref="T-205"]');
      if (!el) throw new Error('no chip yet');
      return el;
    });
    await user.keyboard('{Shift>}');
    await user.click(chip);
    await user.keyboard('{/Shift}');
    await waitFor(() => {
      expect(router.state.location.pathname).toBe('/tasks/T-205');
    });
    await waitFor(() => {
      expect(screen.queryByRole('dialog', { name: 'Ask' })).toBeNull();
    });
    await screen.findByRole('heading', { name: 'Simplify pricing page layout' });
    await waitFor(() => {
      expect(document.activeElement).toHaveAttribute('data-view-heading');
    });
  });

  it('Continue in a thread goes to Home’s box in Start a thread, and sends nothing', async () => {
    answering('[[M-41]] agreed on it.', ['M-41']);
    const { user, router } = await at('/tasks/T-205');
    await screen.findByRole('heading', { name: 'Simplify pricing page layout' });
    await pressCmdJ(user);
    const dialog = await overlay();
    await user.type(await overlayInput(), 'What is left to do?');
    await user.click(within(dialog).getByRole('button', { name: 'Send' }));
    await within(dialog).findByText(/agreed on it/, {}, { timeout: 3000 });
    const threads = mockThreads.writes.length;
    await user.click(within(dialog).getByRole('button', { name: 'Continue in a thread' }));
    await waitFor(() => {
      expect(screen.queryByRole('dialog', { name: 'Ask' })).toBeNull();
    });
    await waitFor(() => {
      expect(router.state.location.pathname).toBe('/');
    });
    const region = await screen.findByRole('region', { name: 'Start a thread' });
    expect(within(region).getByRole('textbox', { name: 'Describe the work' })).toHaveValue(
      'What is left to do?',
    );
    // The question's context and its citations, titled as they resolve.
    expect(within(region).getByRole('button', { name: 'Remove T-205' })).toBeVisible();
    expect(within(region).getByRole('button', { name: 'Remove M-41' })).toBeVisible();
    expect(await within(region).findByText(TITLE_205)).toBeVisible();
    expect(await within(region).findByText('Growth sync')).toBeVisible();
    expect(mockThreads.writes.slice(threads).filter((w) => w.method === 'POST')).toEqual([]);
    expect(mockAsks.writes).toHaveLength(1);
  });
});

describe('the ⌘K Ask row (plan E14, SHL-FR-16)', () => {
  it('is the last row, after "Search for …", and opens the overlay with the query', async () => {
    const { user } = await at('/tasks');
    await screen.findByRole('textbox', { name: 'Filter tasks' });
    await user.keyboard('{Meta>}k{/Meta}');
    const palette = await screen.findByRole('dialog', { name: 'Command palette' });
    await user.type(
      within(palette).getByRole('combobox', { name: 'Search or run a command' }),
      'pricing',
    );
    const row = await within(palette).findByRole('option', { name: /Ask: pricing/ });
    expect(row).toHaveTextContent('An answer with sources, from what you can open');
    expect(row).toHaveTextContent('⌘J');
    await waitFor(() => {
      const options = within(palette).getAllByRole('option');
      expect(options.at(-1)).toBe(row);
      expect(options.at(-2)).toHaveTextContent('Search for "pricing"');
    });
    expect(within(palette).getByRole('group', { name: 'Ask' })).toContainElement(row);
    await user.click(row);
    expect(await overlayInput()).toHaveValue('pricing');
    await waitFor(() => {
      expect(screen.queryByRole('dialog', { name: 'Command palette' })).toBeNull();
    });
  });

  it('is absent for an empty query and for commands after ">"', async () => {
    const { user } = await at('/tasks');
    await screen.findByRole('textbox', { name: 'Filter tasks' });
    await user.keyboard('{Meta>}k{/Meta}');
    const palette = await screen.findByRole('dialog', { name: 'Command palette' });
    const input = within(palette).getByRole('combobox', { name: 'Search or run a command' });
    await settle();
    expect(within(palette).queryByRole('option', { name: /^Ask:/ })).toBeNull();
    await user.type(input, '> theme');
    await within(palette).findByRole('option', { name: /Switch theme/ });
    expect(within(palette).queryByRole('option', { name: /^Ask:/ })).toBeNull();
  });
});

describe('Ask unavailable (plan E15, SHL-FR-148)', () => {
  it('binds nothing, shows no ⌘K row and no Home hint', async () => {
    const { user } = await at('/tasks/T-3', { ask: false });
    await screen.findByRole('heading', { name: 'Follow up with Northstar' });
    await pressCmdJ(user);
    await settle();
    expect(screen.queryByRole('dialog', { name: 'Ask' })).toBeNull();

    await user.keyboard('{Meta>}k{/Meta}');
    const palette = await screen.findByRole('dialog', { name: 'Command palette' });
    await user.type(
      within(palette).getByRole('combobox', { name: 'Search or run a command' }),
      'pricing',
    );
    await within(palette).findByRole('option', { name: /Search for "pricing"/ });
    expect(within(palette).queryByRole('option', { name: /^Ask:/ })).toBeNull();
    // ⌘J over the palette does nothing either: the palette stays.
    await pressCmdJ(user);
    await settle();
    expect(screen.getByRole('dialog', { name: 'Command palette' })).toBeInTheDocument();
    expect(screen.queryByRole('dialog', { name: 'Ask' })).toBeNull();
  });

  it('Home hints ⌘J only where Ask is offered', async () => {
    await at('/');
    expect(await screen.findByText('ask from anywhere')).toBeInTheDocument();
  });

  it('Home has no ⌘J hint where Ask is not offered', async () => {
    await at('/', { ask: false });
    await screen.findByRole('button', { name: /^Needs you/ });
    expect(screen.getByText('search')).toBeInTheDocument();
    expect(screen.queryByText('ask from anywhere')).toBeNull();
  });
});

describe('Ctrl as the modifier (Windows, Linux)', () => {
  it('Ctrl+J inside the thread console is left to the terminal; elsewhere it opens Ask', async () => {
    // The owner sees the console where the agent is (OS5c-3 D1).
    const rec = mockThreads.threads.get('TH-1');
    if (rec) rec.thread.driver = 'console';
    const { user } = await at('/threads/TH-1?mode=console', { platform: 'other' });
    await screen.findByRole('tabpanel', { name: 'Terminal' });
    const terminal = await waitFor(() => {
      const el = document.querySelector<HTMLElement>('.xterm textarea');
      if (!el) throw new Error('the terminal has not drawn yet');
      return el;
    });
    terminal.focus();
    await user.keyboard('{Control>}j{/Control}');
    await settle();
    expect(screen.queryByRole('dialog', { name: 'Ask' })).toBeNull();

    terminal.blur();
    await user.keyboard('{Control>}j{/Control}');
    expect(await overlay()).toBeInTheDocument();
  });
});
