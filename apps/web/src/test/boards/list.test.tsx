import { screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { describe, expect, it } from 'vitest';
import { mockBoards } from '@/mocks/boards';
import { MOCK_USERS } from '@/mocks/fixtures';
import { takeNotifications } from '@/data/notify';
import { runAxe } from '../axe';
import { open, setupBoardsWorld } from './harness';

setupBoardsWorld();

const maya = MOCK_USERS[0]?.user.id ?? '';
const titles = (): string[] =>
  screen
    .queryAllByRole('article')
    .map((card) => within(card).getAllByRole('link')[0]?.textContent ?? '');
const card = (title: string): HTMLElement => {
  const found = screen
    .getAllByRole('article')
    .find((c) => within(c).queryByRole('link', { name: title }) !== null);
  if (!found) throw new Error(`no card for ${title}`);
  return found;
};
const starButton = (title: string, starred: boolean): HTMLElement =>
  within(card(title)).getByRole('button', { name: `${starred ? 'Unstar' : 'Star'} ${title}` });
const loaded = async (): Promise<void> => {
  await screen.findByRole('link', { name: 'Sprint 41 retro' });
};

describe('the Boards list (BD3 T2)', () => {
  it('shows each board as a card: title, owner name, last edit and key, never an id', async () => {
    await open('/boards');
    await loaded();
    const retro = card('Sprint 41 retro');
    expect(await within(retro).findByText('Maya Lind')).toBeVisible();
    expect(within(retro).getByText(/Edited/)).toBeVisible();
    expect(within(retro).getByText('B-7')).toBeVisible();
    // Another person's board names its owner.
    const story = card('Story map: Agents API');
    expect(await within(story).findByText('Omar Haddad')).toBeVisible();
    expect(document.body.textContent).not.toMatch(/0192f3a0-/);
  });

  it('lists the boards the last opened first, as the server orders them', async () => {
    await open('/boards');
    await loaded();
    expect(titles()).toEqual([
      'Sprint 41 retro',
      'Q4 planning',
      'Story map: Agents API',
      'Onboarding journey',
      'Pricing experiments brainstorm',
      'Checkout flow',
    ]);
  });

  it('marks a restricted board with its access chip, an imported one with its source', async () => {
    await open('/boards');
    await loaded();
    expect(within(card('Checkout flow')).getByText('Restricted')).toBeVisible();
    expect(within(card('Sprint 41 retro')).queryByText('Restricted')).toBeNull();
    expect(within(card('Onboarding journey')).getByText('Imported from Miro')).toBeVisible();
  });

  it('reaches the boards past the first page with Load more', async () => {
    const template = mockBoards.boards.get('B-7');
    if (!template) throw new Error('no B-7');
    // 60 more boards: the first page holds 50.
    for (let n = 100; n < 160; n += 1) {
      const key = `B-${String(n)}`;
      mockBoards.boards.set(key, {
        ...template,
        key,
        number: n,
        id: `0198f0c0-3000-7000-8000-${String(n).padStart(12, '0')}`,
        title: `Extra board ${String(n)}`,
        opened: new Map(),
        updatedAt: new Date(Date.UTC(2026, 0, 1, 0, 0, 0) + n * 1000).toISOString(),
      });
    }
    await open('/boards');
    await loaded();
    expect(screen.getAllByRole('article')).toHaveLength(50);
    await userEvent.click(screen.getByRole('button', { name: 'Load more' }));
    await waitFor(() => {
      expect(screen.getAllByRole('article').length).toBeGreaterThan(50);
    });
    await waitFor(() => {
      expect(screen.queryByRole('button', { name: 'Load more' })).toBeNull();
    });
    // The six boards of the fixtures and the 60 more.
    expect(screen.getAllByRole('article')).toHaveLength(66);
  });

  it('puts a board first for Last opened once it has been opened', async () => {
    const { router } = await open('/boards');
    await loaded();
    expect(titles().at(-1)).toBe('Checkout flow');
    await router.navigate({ to: '/boards/$key', params: { key: 'B-9' } });
    await screen.findByRole('application', { name: 'Board canvas' });
    await waitFor(() => {
      expect(screen.getByText('Saved')).toBeVisible();
    });
    await waitFor(() => {
      expect(mockBoards.boards.get('B-9')?.opened.get(maya)).toBeDefined();
    });
    await router.navigate({ to: '/boards' });
    await loaded();
    await waitFor(
      () => {
        expect(titles()[0]).toBe('Checkout flow');
      },
      { timeout: 4000 },
    );
  });

  it('draws a card per board', async () => {
    await open('/boards');
    await loaded();
    expect(screen.getAllByRole('article')).toHaveLength(6);
  });

  it('filters Mine, Starred and back to All', async () => {
    const user = userEvent.setup();
    await open('/boards');
    await loaded();
    await user.click(screen.getByRole('button', { name: 'Mine' }));
    await waitFor(() => {
      expect(titles()).toEqual(['Sprint 41 retro', 'Q4 planning']);
    });
    await user.click(screen.getByRole('button', { name: 'Starred' }));
    await waitFor(() => {
      expect(titles()).toEqual([
        'Sprint 41 retro',
        'Story map: Agents API',
        'Pricing experiments brainstorm',
      ]);
    });
    expect(screen.getByRole('button', { name: 'Starred' })).toHaveAttribute('aria-pressed', 'true');
    await user.click(screen.getByRole('button', { name: 'All' }));
    await waitFor(() => {
      expect(titles()).toHaveLength(6);
    });
  });

  it('searches by title and says so when nothing matches', async () => {
    const user = userEvent.setup();
    await open('/boards');
    await loaded();
    await user.type(screen.getByRole('textbox', { name: 'Search boards' }), 'story');
    await waitFor(() => {
      expect(titles()).toEqual(['Story map: Agents API']);
    });
    await user.clear(screen.getByRole('textbox', { name: 'Search boards' }));
    await user.type(screen.getByRole('textbox', { name: 'Search boards' }), 'zzz');
    expect(await screen.findByText('No boards match.')).toBeVisible();
    expect(screen.queryAllByRole('article')).toHaveLength(0);
  });

  it('sorts as the server does when the sort changes', async () => {
    const user = userEvent.setup();
    await open('/boards');
    await loaded();
    await user.selectOptions(screen.getByRole('combobox', { name: 'Sort boards' }), 'title');
    await waitFor(() => {
      expect(titles()[0]).toBe('Checkout flow');
    });
    expect(titles()).toEqual([
      'Checkout flow',
      'Onboarding journey',
      'Pricing experiments brainstorm',
      'Q4 planning',
      'Sprint 41 retro',
      'Story map: Agents API',
    ]);
  });

  it('lists the templates on the Templates tab and makes a board from one', async () => {
    const user = userEvent.setup();
    const { router } = await open('/boards');
    await loaded();
    await user.click(screen.getByRole('button', { name: 'Templates' }));
    const retro = await screen.findByRole('button', { name: /Retrospective/ });
    expect(within(retro).getByText('Built-in template')).toBeVisible();
    expect(screen.queryByRole('button', { name: /Blank board/ })).toBeNull();
    const company = screen.getByRole('button', { name: /Customer discovery/ });
    expect(within(company).getByText('Company template')).toBeVisible();
    await user.click(retro);
    await waitFor(() => {
      expect(router.state.location.pathname).toBe('/boards/B-21');
    });
    // Opening the new board records the open after the create, so the create is not the last write.
    const create = mockBoards.writes.find(
      (w) => w.method === 'POST' && w.path === '/api/v1/boards',
    );
    expect(create?.body).toEqual({ template: 'retro' });
  });

  it('toggles the star at once and keeps it once the server has it', async () => {
    const user = userEvent.setup();
    await open('/boards');
    await loaded();
    expect(starButton('Q4 planning', false)).toHaveAttribute('aria-pressed', 'false');
    mockBoards.delayMs = 300;
    await user.click(starButton('Q4 planning', false));
    // Before the server answers, the star is already on.
    await waitFor(() => {
      expect(starButton('Q4 planning', true)).toHaveAttribute('aria-pressed', 'true');
    });
    expect(mockBoards.boards.get('B-3')?.stars.has(maya)).toBe(false);
    await waitFor(() => {
      expect(mockBoards.boards.get('B-3')?.stars.has(maya)).toBe(true);
    });
    mockBoards.delayMs = 0;
    await waitFor(() => {
      expect(starButton('Q4 planning', true)).toHaveAttribute('aria-pressed', 'true');
    });
  });

  it('puts the star back and says so when the server refuses it', async () => {
    const user = userEvent.setup();
    await open('/boards');
    await loaded();
    mockBoards.failWrites = { status: 403, times: 1, detail: 'No access' };
    await user.click(starButton('Q4 planning', false));
    await waitFor(() => {
      expect(starButton('Q4 planning', false)).toHaveAttribute('aria-pressed', 'false');
    });
    expect(takeNotifications().map((n) => n.title)).toContain('Could not star the board');
  });

  it('opens a board from its card', async () => {
    const user = userEvent.setup();
    const { router } = await open('/boards');
    await loaded();
    await user.click(screen.getByRole('link', { name: 'Checkout flow' }));
    await waitFor(() => {
      expect(router.state.location.pathname).toBe('/boards/B-9');
    });
  });

  it('has no critical or serious accessibility violations', async () => {
    await open('/boards');
    await loaded();
    expect(await runAxe(document.body)).toEqual([]);
  });
});

describe('board thumbnails on the list (BRD-FR-01)', () => {
  it('shows the rendered file on a board that has one and the stand-in on the others', async () => {
    const retro = mockBoards.boards.get('B-7');
    if (!retro) throw new Error('no B-7');
    retro.thumbnailFileId = 'f-thumb-7';
    await open('/boards');
    await loaded();
    const picture = card('Sprint 41 retro').querySelector('img');
    expect(picture?.getAttribute('src')).toBe('/api/v1/files/f-thumb-7/content');
    expect(card('Q4 planning').querySelector('img')).toBeNull();
  });
});
