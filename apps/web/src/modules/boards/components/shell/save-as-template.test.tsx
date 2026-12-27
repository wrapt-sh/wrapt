import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import type { ReactElement } from 'react';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import type { BoardRecord } from '../../types';
import { BoardMenu } from './BoardMenu';
import { SaveAsTemplateDialog, templateProblems } from './SaveAsTemplateDialog';

const saveAsTemplate = vi.fn((_ref: string, body: unknown, key?: string) =>
  Promise.resolve({ key: 'B-30', title: 'Retro kit', body, idem: key }),
);
const notify = vi.fn();
const invalidateQueries = vi.fn(() => Promise.resolve());

vi.mock('@/shell/sdk', () => ({
  guardedMutationFn: <V, R>(fn: (variables: V) => Promise<R>) => fn,
  invalidateQueries: () => invalidateQueries(),
  notify: (toast: unknown) => {
    notify(toast);
  },
}));
vi.mock('@tanstack/react-router', () => ({ useNavigate: () => vi.fn() }));
vi.mock('../../requests', () => ({
  templatesQuery: () => ({
    queryKey: ['boards', 'aux', 'templates'],
    queryFn: () =>
      Promise.resolve({
        items: [
          { id: 'blank', category: 'All' },
          { id: 'retro', category: 'Retrospectives' },
          { id: 'kanban', category: 'Planning' },
        ],
      }),
  }),
  saveAsTemplate: (ref: string, body: unknown, key?: string) => saveAsTemplate(ref, body, key),
  duplicateBoard: vi.fn(),
  boardLifecycle: vi.fn(),
  trashBoard: vi.fn(),
}));

const board = {
  id: '0198f0c0-3000-7000-8000-000000000003',
  key: 'B-3',
  ref: 'B-3',
  title: 'Sprint retro',
  description: 'What to start and stop.',
  my_role: 'owner',
} as unknown as BoardRecord;

beforeEach(() => {
  saveAsTemplate.mockClear();
  notify.mockClear();
  invalidateQueries.mockClear();
});

function renderWithClient(ui: ReactElement) {
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  return render(<QueryClientProvider client={client}>{ui}</QueryClientProvider>);
}

describe('templateProblems', () => {
  it('requires a title and a category and limits the lengths', () => {
    expect(templateProblems({ title: 'A', category: 'Company', description: '' })).toEqual({});
    expect(templateProblems({ title: '  ', category: 'Company', description: '' }).title).toMatch(
      /title/,
    );
    expect(templateProblems({ title: 'A', category: '', description: '' }).category).toMatch(
      /category/,
    );
    expect(
      templateProblems({ title: 'A', category: 'x'.repeat(65), description: '' }).category,
    ).toMatch(/64/);
    expect(
      templateProblems({ title: 'x'.repeat(256), category: 'C', description: '' }).title,
    ).toMatch(/255/);
  });
});

describe('Save as template dialog (BD4 T8)', () => {
  it('starts from the board, suggests the picker categories and posts with an Idempotency-Key', async () => {
    const onClose = vi.fn();
    renderWithClient(<SaveAsTemplateDialog board={board} onClose={onClose} />);
    const user = userEvent.setup();
    const title = screen.getByRole('textbox', { name: 'Title' });
    expect(title).toHaveValue('Sprint retro');
    expect(screen.getByRole('textbox', { name: 'Description' })).toHaveValue(
      'What to start and stop.',
    );
    await waitFor(() => {
      const options = Array.from(document.querySelectorAll('datalist option')).map((o) =>
        o.getAttribute('value'),
      );
      expect(options).toEqual(['Company', 'Retrospectives', 'Planning']);
    });
    await user.clear(title);
    await user.type(title, 'Retro kit');
    const category = screen.getByRole('combobox', { name: 'Category' });
    await user.clear(category);
    await user.type(category, 'Retrospectives');
    await user.click(screen.getByRole('button', { name: 'Save template' }));
    await waitFor(() => {
      expect(saveAsTemplate).toHaveBeenCalledTimes(1);
    });
    const [ref, body, key] = saveAsTemplate.mock.calls[0] ?? [];
    expect(ref).toBe('B-3');
    expect(body).toEqual({
      title: 'Retro kit',
      category: 'Retrospectives',
      description: 'What to start and stop.',
    });
    expect(typeof key).toBe('string');
    expect(key).not.toBe('');
    await waitFor(() => {
      expect(onClose).toHaveBeenCalled();
    });
    expect(notify).toHaveBeenCalledWith({ title: 'Saved “Retro kit” as a template' });
    expect(invalidateQueries).toHaveBeenCalled();
  });

  it('shows what is wrong and sends nothing', async () => {
    renderWithClient(<SaveAsTemplateDialog board={board} onClose={vi.fn()} />);
    const user = userEvent.setup();
    await user.clear(screen.getByRole('textbox', { name: 'Title' }));
    await user.click(screen.getByRole('button', { name: 'Save template' }));
    expect(screen.getByText('Enter a title.')).toBeInTheDocument();
    expect(screen.getByRole('textbox', { name: 'Title' })).toHaveAttribute('aria-invalid', 'true');
    expect(saveAsTemplate).not.toHaveBeenCalled();
  });

  it('shows the server refusal and stays open', async () => {
    saveAsTemplate.mockRejectedValueOnce(new Error('Only the owner saves a template.'));
    const onClose = vi.fn();
    renderWithClient(<SaveAsTemplateDialog board={board} onClose={onClose} />);
    await userEvent.click(screen.getByRole('button', { name: 'Save template' }));
    expect(await screen.findByRole('alert')).toBeInTheDocument();
    expect(onClose).not.toHaveBeenCalled();
  });
});

describe('the board menu (BD4 T8)', () => {
  it('offers Save as template to the owner only, and Version history when supplied', async () => {
    const user = userEvent.setup();
    const { unmount } = renderWithClient(
      <BoardMenu board={board} onExport={vi.fn()} onVersions={vi.fn()} />,
    );
    await user.click(screen.getByRole('button', { name: 'Board menu' }));
    expect(await screen.findByRole('menuitem', { name: 'Save as template…' })).toBeInTheDocument();
    expect(screen.getByRole('menuitem', { name: 'Version history' })).toBeInTheDocument();
    await user.click(screen.getByRole('menuitem', { name: 'Save as template…' }));
    expect(await screen.findByRole('dialog', { name: 'Save as template' })).toBeInTheDocument();
    unmount();

    const editor = { ...board, my_role: 'editor' } as BoardRecord;
    renderWithClient(<BoardMenu board={editor} onExport={vi.fn()} />);
    await user.click(screen.getByRole('button', { name: 'Board menu' }));
    expect(await screen.findByRole('menuitem', { name: 'Duplicate board' })).toBeInTheDocument();
    expect(screen.queryByRole('menuitem', { name: 'Save as template…' })).toBeNull();
    expect(screen.queryByRole('menuitem', { name: 'Version history' })).toBeNull();
  });
});
