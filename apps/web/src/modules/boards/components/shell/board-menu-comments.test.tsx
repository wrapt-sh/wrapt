import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { render, screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { describe, expect, it, vi } from 'vitest';
import type { BoardRecord } from '../../types';
import { BoardMenu } from './BoardMenu';

vi.mock('@/shell/sdk', () => ({
  guardedMutationFn: <V, R>(fn: (variables: V) => Promise<R>) => fn,
  invalidateQueries: () => Promise.resolve(),
  notify: vi.fn(),
}));
vi.mock('@tanstack/react-router', () => ({ useNavigate: () => vi.fn() }));
vi.mock('../../requests', () => ({
  templatesQuery: () => ({ queryKey: ['t'], queryFn: () => Promise.resolve({ items: [] }) }),
  saveAsTemplate: vi.fn(),
  duplicateBoard: vi.fn(),
  boardLifecycle: vi.fn(),
  trashBoard: vi.fn(),
}));

const board = { key: 'B-7', my_role: 'commenter', title: 'Retro' } as unknown as BoardRecord;

function renderMenu(onComments?: () => void) {
  const client = new QueryClient();
  render(
    <QueryClientProvider client={client}>
      <BoardMenu
        board={board}
        onExport={vi.fn()}
        {...(onComments === undefined ? {} : { onComments })}
      />
    </QueryClientProvider>,
  );
}

describe('the Comments entry of the board menu (BD4 T6)', () => {
  it('opens the board comments', async () => {
    const onComments = vi.fn();
    renderMenu(onComments);
    await userEvent.click(screen.getByRole('button', { name: 'Board menu' }));
    await userEvent.click(await screen.findByRole('menuitem', { name: 'Comments' }));
    expect(onComments).toHaveBeenCalledTimes(1);
  });

  it('is not there when comments are off (viewers)', async () => {
    renderMenu();
    await userEvent.click(screen.getByRole('button', { name: 'Board menu' }));
    await screen.findByRole('menuitem', { name: 'Duplicate board' });
    expect(screen.queryByRole('menuitem', { name: 'Comments' })).toBeNull();
  });
});
