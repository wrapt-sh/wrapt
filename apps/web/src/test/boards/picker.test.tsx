import { screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { describe, expect, it } from 'vitest';
import { mockBoards } from '@/mocks/boards';
import { runAxe } from '../axe';
import { open, setupBoardsWorld } from './harness';

setupBoardsWorld();

const dialog = async (): Promise<HTMLElement> => screen.findByRole('dialog', { name: 'New board' });
/** The template tiles of the picker, in order, once the templates have loaded. */
const tiles = async (): Promise<HTMLElement[]> => {
  const grid = await within(await dialog()).findByRole('group', { name: 'Templates' });
  return within(grid).getAllByRole('button');
};
const names = async (): Promise<string[]> =>
  (await tiles()).map((t) => t.querySelector('b')?.textContent ?? '');

describe('the template picker (BD3 T2)', () => {
  it('opens from ?new=1 with Blank board first and the categories of the templates', async () => {
    await open('/boards?new=1');
    const picker = await dialog();
    expect(await names()).toEqual([
      'Blank board',
      'Retrospective',
      'Kanban',
      'User story map',
      'Flowchart',
      'Brainstorm',
      'SWOT analysis',
      'Customer journey map',
      '2x2 prioritisation',
      'Sprint planning',
      'Customer discovery',
    ]);
    const categories = within(within(picker).getByRole('navigation', { name: 'Categories' }));
    expect(categories.getAllByRole('button').map((b) => b.textContent)).toEqual([
      'All',
      'Retrospectives',
      'Planning',
      'Flows',
      'Brainstorm',
      'Company',
    ]);
    expect(categories.getByRole('button', { name: 'All' })).toHaveAttribute('aria-pressed', 'true');
    // Blank is picked until another is.
    expect((await tiles())[0]).toHaveAttribute('aria-pressed', 'true');
    expect(within(picker).getByRole('button', { name: 'Use Blank board' })).toBeEnabled();
  });

  it('opens from the New board button and leaves with Cancel', async () => {
    const user = userEvent.setup();
    const { router } = await open('/boards');
    await screen.findByRole('link', { name: 'Sprint 41 retro' });
    await user.click(screen.getByRole('button', { name: 'New board' }));
    const picker = await dialog();
    expect(router.state.location.search).toMatchObject({ new: 1 });
    await user.click(within(picker).getByRole('button', { name: 'Cancel' }));
    await waitFor(() => {
      expect(screen.queryByRole('dialog')).toBeNull();
    });
    expect(router.state.location.search).not.toHaveProperty('new');
  });

  it('narrows the grid by category and by search', async () => {
    const user = userEvent.setup();
    await open('/boards?new=1');
    const picker = await dialog();
    await names();
    await user.click(within(picker).getByRole('button', { name: 'Planning' }));
    expect(await names()).toEqual([
      'Kanban',
      'User story map',
      'SWOT analysis',
      '2x2 prioritisation',
      'Sprint planning',
    ]);
    await user.click(within(picker).getByRole('button', { name: 'All' }));
    await user.type(within(picker).getByRole('textbox', { name: 'Search templates' }), 'retro');
    expect(await names()).toEqual(['Retrospective']);
    // The description is searched too, and every word has to occur.
    await user.clear(within(picker).getByRole('textbox', { name: 'Search templates' }));
    await user.type(within(picker).getByRole('textbox', { name: 'Search templates' }), 'cards');
    expect(await names()).toEqual(['Kanban', 'Sprint planning']);
    await user.type(within(picker).getByRole('textbox', { name: 'Search templates' }), ' goal');
    expect(await names()).toEqual(['Sprint planning']);
    await user.clear(within(picker).getByRole('textbox', { name: 'Search templates' }));
    await user.type(within(picker).getByRole('textbox', { name: 'Search templates' }), 'zzz');
    expect(await within(picker).findByText('No templates match.')).toBeVisible();
  });

  it('shows what each template is for', async () => {
    await open('/boards?new=1');
    const picker = await dialog();
    await names();
    expect(
      within(picker).getByText('Start, Stop, Continue columns with room for stickies.'),
    ).toBeVisible();
  });

  it('makes a board from the chosen template and opens it', async () => {
    const user = userEvent.setup();
    const { router } = await open('/boards?new=1');
    const picker = await dialog();
    const tile = (await tiles()).find((t) => t.textContent.startsWith('Retrospective'));
    if (!tile) throw new Error('no Retrospective tile');
    await user.click(tile);
    expect(tile).toHaveAttribute('aria-pressed', 'true');
    await user.click(within(picker).getByRole('button', { name: 'Use Retrospective' }));
    await waitFor(() => {
      expect(router.state.location.pathname).toBe('/boards/B-21');
    });
    const post = mockBoards.writes.find((w) => w.method === 'POST');
    expect(post?.body).toEqual({ template: 'retro' });
    expect(post?.idempotencyKey).toMatch(/\S/);
  });

  it('makes a blank board when Blank is kept, and a company template by its key', async () => {
    const user = userEvent.setup();
    const { router } = await open('/boards?new=1');
    const picker = await dialog();
    await names();
    await user.click(within(picker).getByRole('button', { name: 'Use Blank board' }));
    await waitFor(() => {
      expect(router.state.location.pathname).toBe('/boards/B-21');
    });
    expect(mockBoards.writes.at(-1)?.body).toEqual({});
    await router.navigate({ to: '/boards', search: { new: 1 } });
    const again = await dialog();
    await user.click(within(again).getByRole('button', { name: 'Company' }));
    const tile = (await tiles())[0];
    if (!tile) throw new Error('no company tile');
    await user.click(tile);
    await user.click(within(again).getByRole('button', { name: 'Use Customer discovery' }));
    await waitFor(() => {
      expect(router.state.location.pathname).toBe('/boards/B-22');
    });
    expect(mockBoards.writes.at(-1)?.body).toEqual({ template: 'B-20' });
  });

  it('keeps the picker open and says why when the board cannot be made', async () => {
    const user = userEvent.setup();
    const { router } = await open('/boards?new=1');
    const picker = await dialog();
    await names();
    mockBoards.failWrites = { status: 403, times: 1, detail: 'Guests cannot create boards.' };
    await user.click(within(picker).getByRole('button', { name: 'Use Blank board' }));
    expect(await within(picker).findByRole('alert')).toHaveTextContent(
      'Guests cannot create boards.',
    );
    expect(router.state.location.pathname).toBe('/boards');
    expect(screen.getByRole('dialog', { name: 'New board' })).toBeVisible();
  });

  it('has no critical or serious accessibility violations', async () => {
    await open('/boards?new=1');
    await names();
    expect(await runAxe(document.body)).toEqual([]);
  });
});
