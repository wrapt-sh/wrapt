import { PORTABLE_FORMAT, PORTABLE_VERSION } from '@wrapt/board-engine';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { act, cleanup, render, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import type { ReactElement } from 'react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { ExtensionSlot } from '../../canvas/extensions';
import { registerFrameTemplateExtensions } from '../../canvas/frames/register-templates';
import { fakeUi, itemId, makeBoardStore } from '../../canvas/test-support';
import { FrameTemplateMenu } from './FrameTemplateMenu';
import { itemMenuEntries } from './ItemMenu';
import { SaveFrameTemplateDialog } from './SaveFrameTemplateDialog';

const saveFrameAsTemplate = vi.fn((_ref: string, body: unknown, key?: string) =>
  Promise.resolve({ key: 'B-31', title: 'Retro column', body, idem: key }),
);
const getTemplateItems = vi.fn();
const notify = vi.fn();
const invalidateQueries = vi.fn(() => Promise.resolve());
let templates: { id: string; title: string; category: string; ref: string }[] = [];

vi.mock('@/shell/sdk', () => ({
  guardedMutationFn: <V, R>(fn: (variables: V) => Promise<R>) => fn,
  invalidateQueries: () => invalidateQueries(),
  notify: (toast: unknown) => {
    notify(toast);
  },
}));
vi.mock('../../requests', () => ({
  frameTemplatesQuery: () => ({
    queryKey: ['boards', 'aux', 'frame-templates'],
    queryFn: () => Promise.resolve({ items: templates }),
  }),
  saveFrameAsTemplate: (ref: string, body: unknown, key?: string) =>
    saveFrameAsTemplate(ref, body, key),
  getTemplateItems: (key: string) => getTemplateItems(key) as Promise<unknown>,
}));

/** A frame with one sticky inside it, as `GET /board-templates/{key}/items` returns it. */
const PORTABLE = {
  format: PORTABLE_FORMAT,
  version: PORTABLE_VERSION,
  items: [
    {
      id: 'ft0000000001',
      t: 'frame',
      x: 0,
      y: 0,
      w: 400,
      h: 300,
      r: 0,
      z: 'a01',
      s: {},
      d: { title: 'Start' },
      text: '',
    },
    {
      id: 'ft0000000002',
      t: 'sticky',
      x: 30,
      y: 40,
      w: 150,
      h: 150,
      r: 0,
      z: 'a02',
      s: {},
      d: {},
      text: 'Pair on the flaky test',
      p: 'ft0000000001',
    },
  ],
};

beforeEach(() => {
  templates = [];
  saveFrameAsTemplate.mockClear();
  getTemplateItems.mockReset();
  getTemplateItems.mockResolvedValue(PORTABLE);
  notify.mockClear();
  invalidateQueries.mockClear();
});
afterEach(cleanup);

function renderWithClient(ui: ReactElement) {
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  return render(<QueryClientProvider client={client}>{ui}</QueryClientProvider>);
}

describe('Save frame as template dialog (BD7c2)', () => {
  it('starts from the frame title, posts the frame id with an Idempotency-Key and closes', async () => {
    const onClose = vi.fn();
    renderWithClient(
      <SaveFrameTemplateDialog
        boardKey="B-3"
        frameId={itemId(2)}
        frameTitle="Start"
        onClose={onClose}
      />,
    );
    const user = userEvent.setup();
    expect(screen.getByRole('dialog', { name: 'Save as template' })).toBeInTheDocument();
    const title = screen.getByRole('textbox', { name: 'Title' });
    expect(title).toHaveValue('Start');
    // The dialog moves the focus to the title once it is open; typing before that lands there.
    await waitFor(() => {
      expect(title).toHaveFocus();
    });
    const category = screen.getByRole('combobox', { name: 'Category' });
    await user.clear(category);
    await user.type(category, 'Retrospectives');
    await user.type(screen.getByRole('textbox', { name: 'Description' }), 'One retro column.');
    await user.click(screen.getByRole('button', { name: 'Save template' }));
    await waitFor(() => {
      expect(saveFrameAsTemplate).toHaveBeenCalledTimes(1);
    });
    const [ref, body, key] = saveFrameAsTemplate.mock.calls[0] ?? [];
    expect(ref).toBe('B-3');
    expect(body).toEqual({
      frame_id: itemId(2),
      title: 'Start',
      category: 'Retrospectives',
      description: 'One retro column.',
    });
    expect(typeof key).toBe('string');
    expect(key).not.toBe('');
    await waitFor(() => {
      expect(onClose).toHaveBeenCalled();
    });
    expect(notify).toHaveBeenCalledWith({ title: 'Saved “Retro column” as a template' });
    expect(invalidateQueries).toHaveBeenCalled();
  });

  it('asks for a title and sends nothing without one', async () => {
    renderWithClient(
      <SaveFrameTemplateDialog
        boardKey="B-3"
        frameId={itemId(2)}
        frameTitle="Start"
        onClose={vi.fn()}
      />,
    );
    const user = userEvent.setup();
    await user.clear(screen.getByRole('textbox', { name: 'Title' }));
    await user.click(screen.getByRole('button', { name: 'Save template' }));
    expect(screen.getByText('Enter a title.')).toBeInTheDocument();
    expect(saveFrameAsTemplate).not.toHaveBeenCalled();
  });

  it('shows the server refusal and stays open', async () => {
    saveFrameAsTemplate.mockRejectedValueOnce(new Error('Only the owner saves a template.'));
    const onClose = vi.fn();
    renderWithClient(
      <SaveFrameTemplateDialog
        boardKey="B-3"
        frameId={itemId(2)}
        frameTitle="Start"
        onClose={onClose}
      />,
    );
    await userEvent.click(screen.getByRole('button', { name: 'Save template' }));
    expect(await screen.findByRole('alert')).toBeInTheDocument();
    expect(onClose).not.toHaveBeenCalled();
  });
});

describe('the Frame templates menu of the dock (BD7c2)', () => {
  it('lists the saved frame templates by name and category', async () => {
    templates = [
      { id: 'B-31', title: 'Retro column', category: 'Retrospectives', ref: 'B-31' },
      { id: 'B-32', title: 'Kanban lane', category: 'Planning', ref: 'B-32' },
    ];
    renderWithClient(<FrameTemplateMenu ui={fakeUi()} />);
    await userEvent.click(screen.getByRole('button', { name: 'Frame templates' }));
    const menu = await screen.findByRole('menu', { name: 'Frame templates' });
    expect(await within(menu).findByText('Retro column')).toBeInTheDocument();
    expect(within(menu).getByText('Kanban lane')).toBeInTheDocument();
    expect(within(menu).getByText('Retrospectives')).toBeInTheDocument();
    expect(within(menu).getAllByRole('menuitem')).toHaveLength(2);
    expect(menu.textContent).not.toMatch(/B-3\d/);
  });

  it('says so when there are none', async () => {
    renderWithClient(<FrameTemplateMenu ui={fakeUi()} />);
    await userEvent.click(screen.getByRole('button', { name: 'Frame templates' }));
    expect(
      await screen.findByText(
        'No frame templates yet. Right-click a frame and choose Save as template.',
      ),
    ).toBeInTheDocument();
  });

  it('is disabled for a person who cannot edit', () => {
    renderWithClient(<FrameTemplateMenu ui={fakeUi(makeBoardStore(), {}, true)} />);
    expect(screen.getByRole('button', { name: 'Frame templates' })).toBeDisabled();
  });

  it('inserts the template at the middle of the view, with new ids, as one undo step', async () => {
    templates = [{ id: 'B-31', title: 'Retro column', category: 'Retrospectives', ref: 'B-31' }];
    const store = makeBoardStore([]);
    const ui = fakeUi(store);
    renderWithClient(<FrameTemplateMenu ui={ui} />);
    await userEvent.click(screen.getByRole('button', { name: 'Frame templates' }));
    await userEvent.click(await screen.findByRole('menuitem', { name: /Retro column/ }));
    await waitFor(() => {
      expect(store.sortedItems()).toHaveLength(2);
    });
    expect(getTemplateItems).toHaveBeenCalledWith('B-31');
    const items = store.sortedItems();
    const ids = items.map((item) => item.id);
    expect(ids).not.toContain('ft0000000001');
    expect(ids).not.toContain('ft0000000002');
    const frame = items.find((item) => item.t === 'frame');
    const sticky = items.find((item) => item.t === 'sticky');
    expect(frame).toBeDefined();
    expect(sticky?.g[5]).toBe(frame?.id);
    const centre = ui.centre();
    expect((frame?.g[0] ?? 0) + (frame?.g[2] ?? 0) / 2).toBeCloseTo(centre.x);
    expect((frame?.g[1] ?? 0) + (frame?.g[3] ?? 0) / 2).toBeCloseTo(centre.y);
    // The menu is closed after inserting.
    expect(screen.queryByRole('menu', { name: 'Frame templates' })).toBeNull();
    // One undo step takes the frame and its child away together.
    act(() => {
      store.undo();
    });
    expect(store.sortedItems()).toHaveLength(0);
  });

  it('inserts items shaped like the REST answer, without s, d or text', async () => {
    templates = [{ id: 'B-31', title: 'Retro column', category: 'Retrospectives', ref: 'B-31' }];
    getTemplateItems.mockResolvedValueOnce({
      format: PORTABLE_FORMAT,
      version: PORTABLE_VERSION,
      items: [
        { id: 'ft0000000001', t: 'frame', x: 0, y: 0, w: 400, h: 300, r: 0, z: 'a01' },
        {
          id: 'ft0000000002',
          t: 'sticky',
          x: 30,
          y: 40,
          w: 150,
          h: 150,
          r: 0,
          z: 'a02',
          p: 'ft0000000001',
        },
      ],
    });
    const store = makeBoardStore([]);
    renderWithClient(<FrameTemplateMenu ui={fakeUi(store)} />);
    await userEvent.click(screen.getByRole('button', { name: 'Frame templates' }));
    await userEvent.click(await screen.findByRole('menuitem', { name: /Retro column/ }));
    await waitFor(() => {
      expect(store.sortedItems()).toHaveLength(2);
    });
    expect(notify).not.toHaveBeenCalled();
  });

  it('centres a frame that is not at the origin even with a connector of a zero rectangle', async () => {
    templates = [{ id: 'B-31', title: 'Retro column', category: 'Retrospectives', ref: 'B-31' }];
    getTemplateItems.mockResolvedValueOnce({
      format: PORTABLE_FORMAT,
      version: PORTABLE_VERSION,
      items: [
        {
          id: 'ft0000000001',
          t: 'frame',
          x: 1000,
          y: 1000,
          w: 400,
          h: 300,
          r: 0,
          z: 'a01',
          s: {},
          d: {},
          text: '',
        },
        {
          id: 'ft0000000002',
          t: 'sticky',
          x: 30,
          y: 40,
          w: 100,
          h: 100,
          r: 0,
          z: 'a02',
          s: {},
          d: {},
          text: 'a',
          p: 'ft0000000001',
        },
        {
          id: 'ft0000000003',
          t: 'sticky',
          x: 200,
          y: 40,
          w: 100,
          h: 100,
          r: 0,
          z: 'a03',
          s: {},
          d: {},
          text: 'b',
          p: 'ft0000000001',
        },
        {
          id: 'ft0000000004',
          t: 'connector',
          x: 0,
          y: 0,
          w: 0,
          h: 0,
          r: 0,
          z: 'a04',
          s: {},
          d: {},
          text: '',
          c: {
            a: { i: 'ft0000000002', s: 'r', o: 0.5 },
            b: { i: 'ft0000000003', s: 'l', o: 0.5 },
            shape: 'straight',
          },
        },
      ],
    });
    const store = makeBoardStore([]);
    const ui = fakeUi(store);
    renderWithClient(<FrameTemplateMenu ui={ui} />);
    await userEvent.click(screen.getByRole('button', { name: 'Frame templates' }));
    await userEvent.click(await screen.findByRole('menuitem', { name: /Retro column/ }));
    await waitFor(() => {
      expect(store.sortedItems()).toHaveLength(4);
    });
    const frame = store.sortedItems().find((item) => item.t === 'frame');
    const centre = ui.centre();
    expect((frame?.g[0] ?? 0) + (frame?.g[2] ?? 0) / 2).toBeCloseTo(centre.x);
    expect((frame?.g[1] ?? 0) + (frame?.g[3] ?? 0) / 2).toBeCloseTo(centre.y);
  });

  it('tells the person when the board refuses the items, and changes nothing', async () => {
    templates = [{ id: 'B-31', title: 'Retro column', category: 'Retrospectives', ref: 'B-31' }];
    getTemplateItems.mockResolvedValueOnce({
      format: PORTABLE_FORMAT,
      version: PORTABLE_VERSION,
      items: [{ id: 'ft0000000001', t: 'no-such-kind', x: 0, y: 0, w: 10, h: 10, r: 0 }],
    });
    const store = makeBoardStore([]);
    renderWithClient(<FrameTemplateMenu ui={fakeUi(store)} />);
    await userEvent.click(screen.getByRole('button', { name: 'Frame templates' }));
    await userEvent.click(await screen.findByRole('menuitem', { name: /Retro column/ }));
    await waitFor(() => {
      expect(notify).toHaveBeenCalled();
    });
    expect(store.sortedItems()).toHaveLength(0);
  });

  it('tells the person when the template cannot be read, and changes nothing', async () => {
    templates = [{ id: 'B-31', title: 'Retro column', category: 'Retrospectives', ref: 'B-31' }];
    getTemplateItems.mockRejectedValueOnce(new Error('Not found'));
    const store = makeBoardStore([]);
    renderWithClient(<FrameTemplateMenu ui={fakeUi(store)} />);
    await userEvent.click(screen.getByRole('button', { name: 'Frame templates' }));
    await userEvent.click(await screen.findByRole('menuitem', { name: /Retro column/ }));
    await waitFor(() => {
      expect(notify).toHaveBeenCalled();
    });
    expect(store.sortedItems()).toHaveLength(0);
  });
});

describe('Save as template in the frame menu (BD7c2)', () => {
  const frames = [
    { n: 1, t: 'frame', x: 0, y: 0, w: 400, h: 300, d: { title: 'Start' } },
    { n: 2, x: 20, y: 20, text: 'idea', parent: 1 },
  ] as const;

  it('is offered for a frame to the owner, and not for other items', () => {
    const off = registerFrameTemplateExtensions('B-3', 'owner');
    const ui = fakeUi(makeBoardStore([...frames]));
    expect(itemMenuEntries(ui, itemId(1)).map((entry) => entry.label)).toContain(
      'Save as template…',
    );
    expect(itemMenuEntries(ui, itemId(2)).map((entry) => entry.label)).not.toContain(
      'Save as template…',
    );
    off();
    expect(itemMenuEntries(ui, itemId(1)).map((entry) => entry.label)).not.toContain(
      'Save as template…',
    );
  });

  it('is shown to an editor, who may save a frame as a template', () => {
    const off = registerFrameTemplateExtensions('B-3', 'editor');
    const ui = fakeUi(makeBoardStore([...frames]));
    expect(itemMenuEntries(ui, itemId(1)).map((entry) => entry.label)).toContain(
      'Save as template…',
    );
    off();
  });

  it('is not shown to a viewer', () => {
    const off = registerFrameTemplateExtensions('B-3', 'owner');
    const ui = fakeUi(makeBoardStore([...frames]), {}, true);
    expect(itemMenuEntries(ui, itemId(1)).map((entry) => entry.label)).not.toContain(
      'Save as template…',
    );
    off();
  });

  it('opens the dialog for that frame, named after it', async () => {
    const off = registerFrameTemplateExtensions('B-3', 'owner');
    const ui = fakeUi(makeBoardStore([...frames]));
    renderWithClient(<ExtensionSlot ui={ui} slot="overlays" />);
    const entry = itemMenuEntries(ui, itemId(1)).find((e) => e.label === 'Save as template…');
    act(() => {
      entry?.run();
    });
    expect(await screen.findByRole('dialog', { name: 'Save as template' })).toBeInTheDocument();
    expect(screen.getByRole('textbox', { name: 'Title' })).toHaveValue('Start');
    await userEvent.click(screen.getByRole('button', { name: 'Cancel' }));
    await waitFor(() => {
      expect(screen.queryByRole('dialog')).toBeNull();
    });
    off();
  });
});
