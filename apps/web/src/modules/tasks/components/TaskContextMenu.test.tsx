import { fireEvent, render as renderView, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { useState, type ReactNode } from 'react';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { branchName } from '../model/branch';
import { TASK_SHORTCUTS } from '../model/task-shortcuts';
import type { TaskSummary } from '../types';
import keyboardSource from './TaskKeyboard.tsx?raw';
import { PROPERTY_HINTS } from './pickers';
import { storyClock, storyRows, storyTypes, storyViewer } from './story-data';
import { TaskPeopleProvider } from './story-people';
import { TaskBoardView } from './TaskBoard';
import { TaskContextMenu, type TaskContextMenuProps } from './TaskContextMenu';

const mocks = vi.hoisted(() => ({
  actions: {
    copyText: vi.fn(),
    relate: vi.fn(),
    setParent: vi.fn(),
    remove: vi.fn(),
    toggleFavourite: vi.fn(),
    toggleSubscribed: vi.fn(),
    createCopy: vi.fn(),
    linkAfterCreate: vi.fn(),
  },
  apply: vi.fn(),
  favourites: new Set<string>(),
  subscribed: undefined as boolean | undefined,
}));

// The dialogs register Escape shortcuts; the shortcut host is not part of this unit.
vi.mock('./TaskShortcut', () => ({ TaskShortcut: () => null }));
vi.mock('@/shell/sdk', async (importOriginal) => ({
  ...(await importOriginal<typeof import('@/shell/sdk')>()),
  useShortcutScope: () => undefined,
}));
vi.mock('../hooks/use-task-actions', () => ({
  useTaskActions: () => mocks.actions,
  useFavourites: () => mocks.favourites,
  useTaskSubscribed: () => mocks.subscribed,
}));
vi.mock('../hooks/use-viewer-zone', () => ({ useViewerZone: () => 'UTC' }));
vi.mock('../hooks/use-task-property-patch', () => ({
  useTaskPropertyPatch: () => ({
    patch: { writeState: { disabled: false, label: null } },
    apply: mocks.apply,
  }),
}));

const first = storyRows[0] as TaskSummary;
const second = storyRows[1] as TaskSummary;
const full = {
  ...first,
  description_md: 'Walk through the steps.',
  description_rev: 1,
  custom: {},
};
const catalog = [{ id: 'label-1', name: 'Product', color: '#3b82f6' }];

vi.mock('../api', () => ({
  typesQuery: () => ({ queryKey: ['t', 'types'], queryFn: () => Promise.resolve(storyTypes) }),
  labelsQuery: () => ({ queryKey: ['t', 'labels'], queryFn: () => Promise.resolve(catalog) }),
  taskQuery: (key: string) => ({
    queryKey: ['t', 'task', key],
    queryFn: () => Promise.resolve(full),
  }),
  taskListQuery: () => ({
    queryKey: ['t', 'list'],
    queryFn: () => Promise.resolve({ items: [first, second] }),
  }),
}));

const render = (ui: ReactNode) => renderView(ui, { wrapper: TaskPeopleProvider });

const onNewTask = vi.fn();
const onOpen = vi.fn();
function Host(props: Partial<TaskContextMenuProps>) {
  const [open, setOpen] = useState(true);
  return (
    <TaskContextMenu
      task={first}
      viewer={storyViewer}
      onNewTask={onNewTask}
      onOpen={onOpen}
      menu={{ open, onOpenChange: setOpen, anchor: undefined }}
      {...props}
    />
  );
}

/** The visible label of a menu item without its shortcut hint. */
const labelOf = (item: HTMLElement) => {
  const text = item.textContent;
  const hint = item.querySelector('[data-slot=menu-item-hint]')?.textContent;
  return hint && text.endsWith(hint) ? text.slice(0, -hint.length) : text;
};
const menuLabels = () => screen.getAllByRole('menuitem').map(labelOf);

beforeEach(() => {
  vi.clearAllMocks();
  mocks.favourites = new Set();
  mocks.subscribed = undefined;
  mocks.actions.copyText.mockResolvedValue('Copied');
  mocks.actions.relate.mockResolvedValue({});
  mocks.actions.setParent.mockResolvedValue(true);
  mocks.actions.remove.mockResolvedValue(true);
  mocks.actions.toggleFavourite.mockResolvedValue(true);
  mocks.actions.toggleSubscribed.mockResolvedValue(true);
  mocks.actions.createCopy.mockResolvedValue({ ...full, key: 'T-9', title: 'Copy of it' });
});

describe('TaskContextMenu shortcut keys', () => {
  it('keeps a modifier chord in a filter field away from the task shortcuts', async () => {
    const outer = vi.fn<(key: string) => void>();
    const listen = (event: KeyboardEvent) => {
      outer(event.key);
    };
    document.addEventListener('keydown', listen);
    render(<Host />);
    await screen.findByRole('menu');
    await userEvent
      .setup({ pointerEventsCheck: 0 })
      .click(screen.getByRole('menuitem', { name: /^Priority/ }));
    const filter = await screen.findByRole('combobox', { name: 'Change priority to…' });
    fireEvent.keyDown(filter, { key: 'Backspace', metaKey: true });
    document.removeEventListener('keydown', listen);
    expect(outer).not.toHaveBeenCalled();
  });
});

describe('TaskContextMenu layout', () => {
  it('lists the groups in order with separators between them', async () => {
    render(<Host />);
    await screen.findByRole('menu', { name: 'T-1 actions' });
    expect(menuLabels()).toEqual([
      'Status',
      'Priority',
      'Assignee',
      'Due date',
      'Tags',
      'Type',
      'Create related',
      'Mark as',
      'Copy',
      'Open',
      'Open full page',
      'Make a copy...',
      'Open in a new tab',
      'Favourite',
      'Subscribe',
      'Delete',
    ]);
    expect(screen.getAllByRole('separator')).toHaveLength(4);
    expect(screen.queryByRole('menuitem', { name: 'Move up' })).toBeNull();
  });

  it('adds the Order group only for a manual order', async () => {
    const onMoveUp = vi.fn();
    const onMoveDown = vi.fn();
    render(<Host manual order={{ canMoveUp: false, canMoveDown: true, onMoveUp, onMoveDown }} />);
    await screen.findByRole('menu');
    expect(screen.getAllByRole('separator')).toHaveLength(5);
    expect(screen.getByRole('menuitem', { name: 'Move up' })).toHaveAttribute(
      'aria-disabled',
      'true',
    );
    await userEvent
      .setup({ pointerEventsCheck: 0 })
      .click(screen.getByRole('menuitem', { name: 'Move down' }));
    expect(onMoveDown).toHaveBeenCalledOnce();
    expect(onMoveUp).not.toHaveBeenCalled();
  });

  it('shows no Order group when the order is not manual even if controls are passed', async () => {
    render(
      <Host
        manual={false}
        order={{ canMoveUp: true, canMoveDown: true, onMoveUp: vi.fn(), onMoveDown: vi.fn() }}
      />,
    );
    await screen.findByRole('menu');
    expect(screen.queryByRole('menuitem', { name: 'Move down' })).toBeNull();
  });

  it('makes every submenu trigger a real menu item with a popup', async () => {
    render(<Host />);
    await screen.findByRole('menu');
    for (const name of ['Create related', 'Mark as', 'Copy']) {
      expect(screen.getByRole('menuitem', { name })).toHaveAttribute('aria-haspopup', 'menu');
    }
    // The pickers hold a filter field and a list box, so their triggers open a dialog.
    for (const name of [/^Status/, /^Priority/]) {
      expect(screen.getByRole('menuitem', { name })).toHaveAttribute('aria-haspopup', 'dialog');
    }
  });

  it('labels the open-in-a-new-tab item as a safe external link', async () => {
    render(<Host />);
    const link = await screen.findByRole('menuitem', { name: 'Open in a new tab' });
    expect(link).toHaveAttribute('href', '/tasks/T-1');
    expect(link).toHaveAttribute('target', '_blank');
    expect(link.getAttribute('rel')).toContain('noopener');
  });

  it('gives Open and Open full page an icon like every other item', async () => {
    render(<Host />);
    for (const name of ['Open', 'Open full page', 'Open in a new tab'])
      expect((await screen.findByRole('menuitem', { name })).querySelector('svg')).not.toBeNull();
  });

  it('opens the full page with the list context on a plain click', async () => {
    const openFullPage = vi.fn();
    render(<Host openFullPage={openFullPage} />);
    fireEvent.click(await screen.findByRole('menuitem', { name: 'Open full page' }));
    expect(openFullPage).toHaveBeenCalledWith('T-1');
  });

  it('leaves a modified click on Open full page to the browser', async () => {
    const openFullPage = vi.fn();
    render(<Host openFullPage={openFullPage} />);
    fireEvent.click(await screen.findByRole('menuitem', { name: 'Open full page' }), {
      ctrlKey: true,
    });
    expect(openFullPage).not.toHaveBeenCalled();
  });

  it('switches the Favourite and Subscribe labels with their state', async () => {
    mocks.favourites = new Set(['T-1']);
    mocks.subscribed = true;
    render(<Host />);
    await screen.findByRole('menu');
    expect(menuLabels()).toContain('Remove from favourites');
    expect(menuLabels()).toContain('Unsubscribe');
  });
});

describe('TaskContextMenu shortcut hints', () => {
  it('shows only hints that TaskKeyboard registers', async () => {
    const user = userEvent.setup({ pointerEventsCheck: 0 });
    render(<Host />);
    await screen.findByRole('menu');
    await user.click(screen.getByRole('menuitem', { name: 'Copy' }));
    await screen.findByRole('menuitem', { name: /^Copy ID/ });
    const shown = Array.from(document.querySelectorAll('[data-slot=menu-item-hint]')).map(
      (hint) => hint.textContent,
    );
    expect(shown).toEqual([
      ...['S', 'P', 'A', 'D', 'L', 'T'],
      ...['Alt F', 'Shift S', '⌘ ⌫'],
      ...['⌘ .', '⌘ ⇧ .'],
    ]);
    const known: string[] = Object.values(TASK_SHORTCUTS).map((shortcut) => shortcut.hint);
    for (const hint of shown) expect(known).toContain(hint);
  });

  it('registers every binding the hints name, with the same keys, in TaskKeyboard', () => {
    for (const name of Object.keys(TASK_SHORTCUTS))
      expect(keyboardSource).toContain(`TASK_SHORTCUTS.${name}.keys`);
    const byProperty = {
      Status: 'status',
      Priority: 'priority',
      Assignee: 'assignee',
      Tags: 'tags',
      Type: 'type',
      Due: 'due',
      Parent: 'parent',
    } as const;
    for (const [property, name] of Object.entries(byProperty))
      expect(PROPERTY_HINTS[property as keyof typeof byProperty]).toBe(TASK_SHORTCUTS[name].hint);
  });
});

describe('TaskContextMenu properties', () => {
  it.each([
    ['Status', /^Status/],
    ['Priority', /^Priority/],
    ['Assignee', /^Assignee/],
    ['Due date', /^Due date/],
    ['Tags', /^Tags/],
    ['Type', /^Type/],
  ])('the %s submenu has a filter field', async (_name, trigger) => {
    render(<Host />);
    await screen.findByRole('menu');
    await userEvent
      .setup({ pointerEventsCheck: 0 })
      .click(screen.getByRole('menuitem', { name: trigger }));
    expect(await screen.findByRole('combobox')).toBeVisible();
  });

  it('checks the current value', async () => {
    render(<Host />);
    await screen.findByRole('menu');
    await userEvent
      .setup({ pointerEventsCheck: 0 })
      .click(screen.getByRole('menuitem', { name: /^Priority/ }));
    expect(await screen.findByRole('option', { name: /High/ })).toHaveAttribute(
      'aria-selected',
      'true',
    );
    expect(screen.getByRole('option', { name: /Low/ })).toHaveAttribute('aria-selected', 'false');
  });

  it('applies a digit key in the priority filter and closes the whole menu', async () => {
    const user = userEvent.setup({ pointerEventsCheck: 0 });
    render(<Host />);
    await screen.findByRole('menu');
    await user.click(screen.getByRole('menuitem', { name: /^Priority/ }));
    await screen.findByRole('combobox', { name: 'Change priority to…' });
    await user.keyboard('1');
    expect(mocks.apply).toHaveBeenCalledExactlyOnceWith({ priority: 'urgent' });
    await waitFor(() => {
      expect(screen.queryByRole('menu')).toBeNull();
    });
  });

  it('has no Project property and no Move to project item (PJ8d)', async () => {
    render(<Host />);
    await screen.findByRole('menu');
    expect(screen.queryByRole('menuitem', { name: /project/i })).toBeNull();
  });
});

describe('TaskContextMenu submenu semantics', () => {
  it.each(['Status', 'Priority'])(
    'the %s popup is a dialog, not a menu around a list box',
    async (name) => {
      render(<Host />);
      await screen.findByRole('menu');
      await userEvent
        .setup({ pointerEventsCheck: 0 })
        .click(screen.getByRole('menuitem', { name: new RegExp(`^${name}`) }));
      const popup = await screen.findByRole('dialog', { name });
      expect(within(popup).getByRole('listbox')).toBeInTheDocument();
    },
  );
});

describe('TaskContextMenu create related', () => {
  const open = async () => {
    const user = userEvent.setup({ pointerEventsCheck: 0 });
    render(<Host />);
    await screen.findByRole('menu');
    await user.click(screen.getByRole('menuitem', { name: 'Create related' }));
  };

  it('opens New task and New sub-task with the type of the task', async () => {
    await open();
    fireEvent.click(await screen.findByRole('menuitem', { name: 'New task' }));
    expect(onNewTask).toHaveBeenLastCalledWith({ type: 'dev' });
  });

  it('prefills the parent for a sub-task', async () => {
    await open();
    fireEvent.click(await screen.findByRole('menuitem', { name: 'New sub-task' }));
    expect(onNewTask).toHaveBeenLastCalledWith({ type: 'dev', parent: 'T-1' });
  });

  it.each([
    ['New parent task', 'parent'],
    ['New blocked task', 'blocked'],
    ['New blocking task', 'blocking'],
  ] as const)('%s hands the link plan to the New task window', async (label, kind) => {
    await open();
    fireEvent.click(await screen.findByRole('menuitem', { name: label }));
    expect(onNewTask).toHaveBeenLastCalledWith({ type: 'dev' }, { kind, from: first });
  });
});

describe('TaskContextMenu mark as', () => {
  it.each([
    [
      'Parent of...',
      () => {
        expect(mocks.actions.setParent).toHaveBeenCalledWith('T-2', 'T-1');
      },
    ],
    [
      'Sub-task of...',
      () => {
        expect(mocks.actions.setParent).toHaveBeenCalledWith('T-1', 'T-2');
      },
    ],
    [
      'Related to...',
      () => {
        expect(mocks.actions.relate).toHaveBeenCalledWith('relates_to', 'T-2', 'from');
      },
    ],
    [
      'Blocked by...',
      () => {
        expect(mocks.actions.relate).toHaveBeenCalledWith('blocks', 'T-2', 'to');
      },
    ],
    [
      'Blocking...',
      () => {
        expect(mocks.actions.relate).toHaveBeenCalledWith('blocks', 'T-2', 'from');
      },
    ],
    [
      'Duplicate of...',
      () => {
        expect(mocks.actions.relate).toHaveBeenCalledWith('duplicate_of', 'T-2', 'from');
      },
    ],
  ])('%s picks a task and makes the matching call', async (label, check) => {
    const user = userEvent.setup({ pointerEventsCheck: 0 });
    render(<Host />);
    await screen.findByRole('menu');
    await user.click(screen.getByRole('menuitem', { name: 'Mark as' }));
    fireEvent.click(await screen.findByRole('menuitem', { name: label }));
    const dialog = await screen.findByRole('dialog');
    await user.click(await within(dialog).findByRole('button', { name: /T-2/ }));
    await waitFor(check);
    await waitFor(() => {
      expect(screen.queryByRole('dialog')).toBeNull();
    });
  });
});

describe('TaskContextMenu copy', () => {
  const origin = () => window.location.origin;
  const copyItem = async (name: string | RegExp) => {
    const user = userEvent.setup({ pointerEventsCheck: 0 });
    render(<Host />);
    await screen.findByRole('menu');
    await user.click(screen.getByRole('menuitem', { name: 'Copy' }));
    fireEvent.click(await screen.findByRole('menuitem', { name }));
  };

  it('copies the ID', async () => {
    await copyItem(/^Copy ID/);
    expect(mocks.actions.copyText).toHaveBeenCalledWith('T-1', undefined);
    expect(await screen.findByText('Copied ID')).toBeInTheDocument();
    expect(screen.getByText('Copied ID').closest('[role=status]')).not.toBeNull();
  });

  it('copies the URL', async () => {
    await copyItem('Copy URL');
    expect(mocks.actions.copyText).toHaveBeenCalledWith(`${origin()}/tasks/T-1`, undefined);
  });

  it('copies the title', async () => {
    await copyItem('Copy title');
    expect(mocks.actions.copyText).toHaveBeenCalledWith(first.title, undefined);
  });

  it('copies the title as a Markdown link with an HTML flavour', async () => {
    await copyItem('Copy title as link');
    const url = `${origin()}/tasks/T-1`;
    expect(mocks.actions.copyText).toHaveBeenCalledWith(
      `[T-1 ${first.title}](${url})`,
      `<a href="${url}">T-1 ${first.title}</a>`,
    );
  });

  it('copies the git branch name', async () => {
    await copyItem(/^Copy git branch name/);
    expect(mocks.actions.copyText).toHaveBeenCalledWith(branchName('T-1', first.title), undefined);
  });

  it('copies the task as Markdown, with the description read from the full task', async () => {
    await copyItem('Copy as Markdown');
    await waitFor(() => {
      expect(mocks.actions.copyText).toHaveBeenCalledWith(
        expect.stringContaining(`# T-1 ${first.title}`),
        undefined,
      );
    });
    expect(mocks.actions.copyText.mock.calls[0]?.[0]).toContain('Walk through the steps.');
  });

  it('copies the task as a prompt for an agent', async () => {
    await copyItem('Copy as prompt for an agent');
    await waitFor(() => {
      expect(mocks.actions.copyText).toHaveBeenCalledWith(
        expect.stringContaining('wrapt CLI'),
        undefined,
      );
    });
    expect(mocks.actions.copyText.mock.calls[0]?.[0]).toContain(`Task T-1: ${first.title}`);
  });

  it('announces a clipboard failure', async () => {
    mocks.actions.copyText.mockResolvedValue('Could not copy to the clipboard.');
    await copyItem('Copy URL');
    expect(await screen.findByText('Could not copy to the clipboard.')).toBeInTheDocument();
  });
});

describe('TaskContextMenu actions', () => {
  it('toggles the favourite and the subscription', async () => {
    const user = userEvent.setup({ pointerEventsCheck: 0 });
    render(<Host />);
    await screen.findByRole('menu');
    await user.click(screen.getByRole('menuitem', { name: /^Favourite/ }));
    expect(mocks.actions.toggleFavourite).toHaveBeenCalledOnce();
    expect(await screen.findByText('Added T-1 to favourites')).toBeInTheDocument();
  });

  it('subscribes, or unsubscribes when already subscribed', async () => {
    mocks.subscribed = true;
    const user = userEvent.setup({ pointerEventsCheck: 0 });
    render(<Host />);
    await screen.findByRole('menu');
    await user.click(screen.getByRole('menuitem', { name: /^Unsubscribe/ }));
    expect(mocks.actions.toggleSubscribed).toHaveBeenCalledExactlyOnceWith(true);
  });

  it('makes a copy, then opens it with a toast', async () => {
    const user = userEvent.setup({ pointerEventsCheck: 0 });
    render(<Host />);
    await screen.findByRole('menu');
    await user.click(screen.getByRole('menuitem', { name: 'Make a copy...' }));
    await waitFor(() => {
      expect(onOpen).toHaveBeenCalledWith(expect.objectContaining({ key: 'T-9' }));
    });
    expect(mocks.actions.createCopy).toHaveBeenCalledOnce();
  });

  it('asks before deleting, and Cancel does nothing', async () => {
    const user = userEvent.setup({ pointerEventsCheck: 0 });
    render(<Host />);
    await screen.findByRole('menu');
    await user.click(screen.getByRole('menuitem', { name: /^Delete/ }));
    const dialog = await screen.findByRole('dialog', { name: 'Delete T-1?' });
    expect(mocks.actions.remove).not.toHaveBeenCalled();
    await user.click(within(dialog).getByRole('button', { name: 'Cancel' }));
    await waitFor(() => {
      expect(screen.queryByRole('dialog')).toBeNull();
    });
    expect(mocks.actions.remove).not.toHaveBeenCalled();
  });

  it('deletes after the confirmation', async () => {
    const user = userEvent.setup({ pointerEventsCheck: 0 });
    render(<Host />);
    await screen.findByRole('menu');
    await user.click(screen.getByRole('menuitem', { name: /^Delete/ }));
    const dialog = await screen.findByRole('dialog', { name: 'Delete T-1?' });
    await user.click(within(dialog).getByRole('button', { name: 'Delete' }));
    await waitFor(() => {
      expect(mocks.actions.remove).toHaveBeenCalledOnce();
    });
    await waitFor(() => {
      expect(screen.queryByRole('dialog')).toBeNull();
    });
  });
});

describe('TaskContextMenu on the board', () => {
  const board = () =>
    render(
      <TaskBoardView
        buckets={[{ key: 'todo', count: 2, items: [first, second] }]}
        viewer={storyViewer}
        types={storyTypes}
        {...storyClock}
        manual
        paging={() => ({ more: false, loading: false, error: null, load: () => undefined })}
        onMove={() => undefined}
        onOpenList={() => undefined}
        onNewTask={onNewTask}
      />,
    );

  it('opens on right-click', async () => {
    board();
    fireEvent.contextMenu(screen.getByRole('link', { name: first.title }));
    expect(await screen.findByRole('menu', { name: 'T-1 actions' })).toBeInTheDocument();
  });

  it.each([
    ['ContextMenu', { key: 'ContextMenu' }],
    ['Shift+F10', { key: 'F10', shiftKey: true }],
  ])('opens on %s from the focused card', async (_name, init) => {
    board();
    const card = screen.getByRole('group', { name: `T-1 ${first.title}` });
    card.focus();
    fireEvent.keyDown(card, init);
    expect(await screen.findByRole('menu', { name: 'T-1 actions' })).toBeInTheDocument();
  });

  it('has no Actions button, no underline or pointer, and a hover background', () => {
    const { container } = board();
    expect(screen.queryByRole('button', { name: /^Actions for/ })).toBeNull();
    expect(container.innerHTML).not.toMatch(/hover:underline|cursor-pointer/);
    const card = container.querySelector('[data-kanban-item]');
    expect(card).toHaveClass('hover:bg-hover', 'cursor-default');
    expect(screen.getByRole('region', { name: 'To do' })).toHaveClass('bg-col');
  });

  it('offers Move up and Move down in a manual order', async () => {
    board();
    fireEvent.contextMenu(screen.getByRole('link', { name: second.title }));
    expect(await screen.findByRole('menuitem', { name: 'Move up' })).not.toHaveAttribute(
      'aria-disabled',
      'true',
    );
    expect(screen.getByRole('menuitem', { name: 'Move down' })).toHaveAttribute(
      'aria-disabled',
      'true',
    );
  });
});
