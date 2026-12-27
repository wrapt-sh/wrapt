import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { act, render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { boardItem, fakeUi, itemId, makeBoardStore } from '../test-support';

const moduleRequest = vi.fn<(...args: unknown[]) => unknown>();
const notify = vi.fn();
const currentProjectSlug = vi.fn<() => string | undefined>(() => undefined);

vi.mock('@/shell/sdk', () => ({
  moduleRequest: (...args: unknown[]) => moduleRequest(...args),
  guardedMutationFn: <V, R>(fn: (variables: V) => Promise<R>) => fn,
  invalidateQueries: () => Promise.resolve(),
  notify: (toast: unknown) => {
    notify(toast);
  },
  currentProjectSlug: () => currentProjectSlug(),
  entityQuery: () => undefined,
  useEntity: vi.fn(),
}));

const { canConvertToTask, convertTaskBody, createTaskFromItem, taskDraft } =
  await import('./convert');
const { ConvertToTaskDialog, convertRequest } = await import('./ConvertToTask');
const { registerCardExtensions } = await import('./register');
const { itemMenuEntries } = await import('../../components/shell/ItemMenu');

const ok = (data: unknown) => ({ data, error: undefined, response: { ok: true, status: 201 } });

beforeEach(() => {
  moduleRequest.mockReset();
  notify.mockReset();
  currentProjectSlug.mockReset();
  currentProjectSlug.mockReturnValue(undefined);
  convertRequest.set(null);
});

describe('taskDraft and the request body (BD4 T5)', () => {
  it('uses the first line as the title and the rest as the description', () => {
    const item = boardItem({ t: 'sticky', text: 'Fix checkout\nCart total is wrong\nSee logs' });
    expect(taskDraft(item)).toEqual({
      title: 'Fix checkout',
      description: 'Cart total is wrong\nSee logs',
    });
  });

  it('keeps a card title as the title and its text as the description', () => {
    const item = boardItem({ t: 'card', text: 'Details', d: { title: 'Invite flow' } });
    expect(taskDraft(item)).toEqual({ title: 'Invite flow', description: 'Details' });
  });

  it('falls back to the card body (a template card) when the card has no text', () => {
    const item = boardItem({
      t: 'card',
      text: '',
      d: { title: 'Plan the offsite', body: 'Pick dates and a venue shortlist.' },
    });
    expect(taskDraft(item)).toEqual({
      title: 'Plan the offsite',
      description: 'Pick dates and a venue shortlist.',
    });
  });

  it('is offered for stickies and cards only, and not when locked', () => {
    expect(canConvertToTask(boardItem({ t: 'sticky' }))).toBe(true);
    expect(canConvertToTask(boardItem({ t: 'card' }))).toBe(true);
    for (const t of ['shape', 'image', 'ref_card'] as const) {
      expect(canConvertToTask(boardItem({ t }))).toBe(false);
    }
    expect(canConvertToTask(boardItem({ t: 'sticky', lock: true }))).toBe(false);
  });

  it('sends the board as the source and the item as the anchor', async () => {
    moduleRequest.mockResolvedValue(ok({ key: 'T-300', title: 'Fix checkout' }));
    const task = await createTaskFromItem(
      'B-7',
      'bd0000000001',
      { title: ' Fix checkout ', description: 'Cart' },
      'idem-1',
    );
    expect(task).toEqual({ key: 'T-300', title: 'Fix checkout' });
    expect(moduleRequest).toHaveBeenCalledWith('POST', '/api/v1/tasks', {
      body: {
        title: 'Fix checkout',
        description_md: 'Cart',
        source: { ref: 'B-7', anchor: '#bd0000000001' },
      },
      idempotencyKey: 'idem-1',
    });
    expect(convertTaskBody('B-7', 'x', { title: 'T', description: '  ' })).not.toHaveProperty(
      'description_md',
    );
  });

  it('sends the current project as the query while isolation is on (ADR-0112)', async () => {
    currentProjectSlug.mockReturnValue('halcyon');
    moduleRequest.mockResolvedValue(ok({ key: 'T-301', title: 'Fix checkout' }));
    await createTaskFromItem(
      'B-7',
      'bd0000000001',
      { title: 'Fix checkout', description: '' },
      'idem-2',
    );
    expect(moduleRequest).toHaveBeenCalledWith('POST', '/api/v1/tasks', {
      body: {
        title: 'Fix checkout',
        source: { ref: 'B-7', anchor: '#bd0000000001' },
      },
      query: { project: 'halcyon' },
      idempotencyKey: 'idem-2',
    });
  });
});

function renderDialog(store = makeBoardStore([{ n: 1, x: 0, y: 0, text: 'Fix checkout\nCart' }])) {
  const ui = fakeUi(store);
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  render(
    <QueryClientProvider client={client}>
      <ConvertToTaskDialog ui={ui} boardKey="B-7" itemId={itemId(1)} />
    </QueryClientProvider>,
  );
  return { ui, store };
}

describe('the Convert to task dialog (BD4 T5)', () => {
  it('starts from the item, then turns it into the new task card, one undo step', async () => {
    moduleRequest.mockResolvedValue(ok({ key: 'T-300', title: 'Fix checkout' }));
    const { store } = renderDialog();
    expect(screen.getByRole('textbox', { name: 'Title' })).toHaveValue('Fix checkout');
    expect(screen.getByRole('textbox', { name: 'Description' })).toHaveValue('Cart');
    await userEvent.click(screen.getByRole('button', { name: 'Create task' }));
    await waitFor(() => {
      expect(store.item(itemId(1))?.t).toBe('ref_card');
    });
    expect(store.item(itemId(1))?.d['ref']).toBe('T-300');
    const [, , options] = moduleRequest.mock.calls[0] ?? [];
    expect((options as { body: { source: unknown } }).body.source).toEqual({
      ref: 'B-7',
      anchor: `#${itemId(1)}`,
    });
    expect(notify).toHaveBeenCalledWith(
      expect.objectContaining({
        title: 'Created T-300',
        action: expect.objectContaining({ label: 'Open T-300' }) as unknown,
      }),
    );
    expect(convertRequest.get()).toBeNull();
    act(() => {
      store.undo();
    });
    expect(store.item(itemId(1))?.t).toBe('sticky');
    expect(store.item(itemId(1))?.text).toBe('Fix checkout\nCart');
  });

  it('leaves the item unchanged and shows the error when the task is refused', async () => {
    moduleRequest.mockRejectedValue(new Error('Tasks are read-only right now.'));
    const { store } = renderDialog();
    await userEvent.click(screen.getByRole('button', { name: 'Create task' }));
    expect(await screen.findByRole('alert')).toHaveTextContent('Tasks are read-only right now.');
    expect(store.item(itemId(1))?.t).toBe('sticky');
  });

  it('creates one task for a double submit', async () => {
    let finish: (value: unknown) => void = () => undefined;
    moduleRequest.mockReturnValue(
      new Promise((resolve) => {
        finish = resolve;
      }),
    );
    renderDialog();
    const create = screen.getByRole('button', { name: 'Create task' });
    await userEvent.dblClick(create);
    expect(moduleRequest).toHaveBeenCalledTimes(1);
    await act(async () => {
      finish(ok({ key: 'T-300', title: 'Fix checkout' }));
      await Promise.resolve();
    });
  });

  it('asks for a title', async () => {
    const { store } = renderDialog(makeBoardStore([{ n: 1, x: 0, y: 0, text: '' }]));
    await userEvent.click(screen.getByRole('button', { name: 'Create task' }));
    expect(screen.getByText('Enter a title.')).toBeInTheDocument();
    expect(moduleRequest).not.toHaveBeenCalled();
    expect(store.item(itemId(1))?.t).toBe('sticky');
  });
});

describe('the item menu entry (BD4 T5)', () => {
  const entry = (
    items: Parameters<typeof makeBoardStore>[0],
    readOnly = false,
    tasksEnabled = true,
  ) => {
    const off = registerCardExtensions('B-7', tasksEnabled);
    const ui = fakeUi(makeBoardStore(items), {}, readOnly);
    const found = itemMenuEntries(ui, itemId(1)).find((e) => e.id === 'convert-to-task');
    off();
    return { found, ui };
  };

  it('shows Convert to task for a sticky and a card', () => {
    expect(entry([{ n: 1, x: 0, y: 0 }]).found?.label).toBe('Convert to task');
    expect(entry([{ n: 1, t: 'card', x: 0, y: 0 }]).found).toBeDefined();
  });

  it('hides it for a shape, an image and a Wrapt card', () => {
    for (const t of ['shape', 'image', 'ref_card'] as const) {
      expect(entry([{ n: 1, t, x: 0, y: 0 }]).found).toBeUndefined();
    }
  });

  it('hides it from a read-only person', () => {
    expect(entry([{ n: 1, x: 0, y: 0 }], true).found).toBeUndefined();
  });

  it('hides it, and sends nothing, while Tasks is not enabled (PL7)', () => {
    expect(entry([{ n: 1, x: 0, y: 0 }], false, false).found).toBeUndefined();
    expect(entry([{ n: 1, t: 'card', x: 0, y: 0 }], false, false).found).toBeUndefined();
    expect(moduleRequest).not.toHaveBeenCalled();
  });

  it('opens the dialog for the item', () => {
    const { found } = entry([{ n: 1, x: 0, y: 0 }]);
    found?.run();
    expect(convertRequest.get()).toBe(itemId(1));
  });
});
