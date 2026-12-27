import { act, fireEvent, render, screen, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { describe, expect, it, vi } from 'vitest';
import { columnClasses, Kanban, type KanbanColumn } from './kanban';
import { Menu, MenuContent, MenuItem } from './menu';

const columns: KanbanColumn<{ id: string; title: string }>[] = [
  {
    id: 'todo',
    label: 'To do',
    count: 40,
    items: [
      { id: 'a', title: 'Alpha' },
      { id: 'b', title: 'Beta' },
      { id: 'c', title: 'Gamma' },
    ],
  },
  { id: 'review', label: 'In review', items: [{ id: 'd', title: 'Delta' }] },
  { id: 'done', label: 'Done', items: [] },
];

function setup(reorder = true) {
  const onMove = vi.fn();
  render(
    <Kanban
      columns={columns}
      canReorder={() => reorder}
      onMove={onMove}
      renderItem={(item) => <button type="button">{item.title}</button>}
      renderItemMenu={(item) => <MenuItem>Open {item.title}</MenuItem>}
      itemLabel={(id) => id.toUpperCase()}
      columnLabel={(id) => columns.find((c) => c.id === id)?.label ?? id}
      renderColumnHeader={(column) => (
        <h3>
          {column.label} ({column.count ?? column.items.length})
        </h3>
      )}
      renderColumnFooter={(column) => <span>Footer {column.label}</span>}
    />,
  );
  return onMove;
}

describe('Kanban (A3)', () => {
  it.each([
    { disabled: false, reorder: true },
    { disabled: false, reorder: false },
    { disabled: true, reorder: false },
  ])('keeps cards scrollable with %o', ({ disabled, reorder }) => {
    render(
      <Kanban
        columns={columns}
        disabled={disabled}
        canReorder={() => reorder}
        onMove={vi.fn()}
        renderItem={(item) => item.title}
        itemLabel={(id) => id}
        columnLabel={(id) => id}
      />,
    );
    for (const card of document.querySelectorAll('[data-slot="kanban-card"]'))
      expect(card).not.toHaveClass('touch-none');
  });

  it.each(['mouse', 'touch'] as const)(
    'keeps data-no-drag controls out of the %s sensor',
    async (sensor) => {
      const onMove = vi.fn();
      render(
        <Kanban
          columns={columns}
          canReorder={() => true}
          onMove={onMove}
          renderItem={(item) => (
            <button type="button" data-no-drag>
              <span>{item.title}</span>
            </button>
          )}
          itemLabel={(id) => id}
          columnLabel={(id) => id}
        />,
      );
      const control = screen.getByText('Alpha');
      const touch = { identifier: 1, target: control, clientX: 10, clientY: 10 };
      if (sensor === 'mouse') fireEvent.mouseDown(control, { button: 0, clientX: 10, clientY: 10 });
      else fireEvent.touchStart(control, { touches: [touch], changedTouches: [touch] });
      // A touch on a control must stay excluded even after the drag activation delay.
      await act(() => new Promise((resolve) => setTimeout(resolve, 300)));
      if (sensor === 'mouse') fireEvent.mouseMove(control, { clientX: 50, clientY: 10 });
      else {
        const moved = { ...touch, clientX: 50 };
        fireEvent.touchMove(control, { touches: [moved], changedTouches: [moved] });
      }
      expect(document.querySelector('[aria-live="assertive"]')).not.toHaveTextContent('Picked up');
      expect(control.closest('[data-slot="kanban-card"]')).not.toHaveClass('opacity-40');
      if (sensor === 'mouse') fireEvent.mouseUp(control);
      else fireEvent.touchEnd(control, { touches: [], changedTouches: [touch] });
      expect(onMove).not.toHaveBeenCalled();
    },
  );

  it('uses transparent columns and compact cards without a handle or a visible rest menu', () => {
    setup();
    expect(document.querySelector('[data-slot="kanban"]')).toHaveClass(
      'grid',
      'auto-cols-[minmax(250px,1fr)]',
      'gap-3.5',
      'px-6',
      'py-4',
    );
    expect(screen.getByRole('region', { name: 'To do' })).toHaveClass(
      'rounded-[10px]',
      'bg-transparent',
      'p-1',
      'gap-2',
    );
    expect(screen.getByRole('region', { name: 'To do' })).not.toHaveClass('border', 'bg-sunken');
    const card = screen.getByText('Alpha').closest('[data-kanban-item]');
    expect(card).toHaveClass(
      'border-line',
      'rounded-md',
      'px-3',
      'py-2.5',
      'shadow-sm',
      'hover:border-line-2',
    );
    expect(screen.queryByRole('button', { name: /^Move [A-D]$/ })).toBeNull();
    expect(screen.getByRole('button', { name: 'Actions for A' })).toHaveClass(
      'opacity-0',
      'group-hover/kanban-card:opacity-100',
      'group-focus-within/kanban-card:opacity-100',
    );
    expect(screen.getByText(/Drag a card to move it/)).toHaveTextContent(/Shift\+F10/);
    expect(screen.getByText(/Drag a card to move it/)).not.toHaveTextContent('Move button');
  });

  it.each(['right-click', 'Shift+F10', 'ContextMenu'])(
    'opens the card menu with %s from inside the card',
    async (gesture) => {
      setup();
      const content = screen.getByRole('button', { name: 'Alpha' });
      content.focus();
      if (gesture === 'right-click') fireEvent.contextMenu(content);
      else
        fireEvent.keyDown(
          content,
          gesture === 'Shift+F10' ? { key: 'F10', shiftKey: true } : { key: 'ContextMenu' },
        );
      expect(await screen.findByRole('menuitem', { name: 'Open Alpha' })).toBeInTheDocument();
      expect(screen.getByRole('menuitem', { name: 'Move to ▸ In review' })).toBeInTheDocument();
      expect(screen.getByRole('menuitem', { name: 'Move down' })).toBeInTheDocument();
    },
  );

  it('renders generic content, empty columns and header/footer slots without imposing a bound', () => {
    setup();
    expect(screen.getByRole('heading', { name: 'To do (40)' })).toBeInTheDocument();
    expect(
      within(screen.getByRole('region', { name: 'Done' })).queryAllByRole('listitem'),
    ).toHaveLength(0);
    expect(screen.getByText('Footer In review')).toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Alpha' })).toBeInTheDocument();
  });

  it.each([
    ['Move down', 'a', { itemId: 'a', from: 'todo', to: 'todo', afterId: 'b', beforeId: 'c' }],
    ['Move up', 'c', { itemId: 'c', from: 'todo', to: 'todo', afterId: 'a', beforeId: 'b' }],
    [
      'Move to ▸ In review',
      'a',
      { itemId: 'a', from: 'todo', to: 'review', afterId: null, beforeId: 'd' },
    ],
    [
      'Move to ▸ Done',
      'b',
      { itemId: 'b', from: 'todo', to: 'done', afterId: null, beforeId: null },
    ],
  ])('menu %s supplies target-column neighbours', async (action, id, payload) => {
    const onMove = setup();
    const user = userEvent.setup();
    await user.click(screen.getByRole('button', { name: `Actions for ${id.toUpperCase()}` }));
    await user.click(await screen.findByRole('menuitem', { name: action }));
    expect(onMove).toHaveBeenCalledExactlyOnceWith(payload);
  });

  it('omits reorder actions when canReorder is false and emits no anchors for a status move', async () => {
    const onMove = setup(false);
    const user = userEvent.setup();
    await user.click(screen.getByRole('button', { name: 'Actions for A' }));
    expect(screen.queryByRole('menuitem', { name: 'Move up' })).toBeNull();
    expect(screen.queryByRole('menuitem', { name: 'Move down' })).toBeNull();
    await user.click(await screen.findByRole('menuitem', { name: 'Move to ▸ In review' }));
    expect(onMove).toHaveBeenCalledExactlyOnceWith({
      itemId: 'a',
      from: 'todo',
      to: 'review',
      beforeId: null,
      afterId: null,
    });
  });

  it('disables boundary reorder actions and keyboard pickup on the card content', async () => {
    const onMove = setup();
    const user = userEvent.setup();
    screen.getByRole('button', { name: 'Alpha' }).focus();
    fireEvent.keyDown(document.activeElement ?? document.body, { code: 'Space', key: ' ' });
    expect(document.querySelector('[aria-live="assertive"]')).not.toHaveTextContent('Picked up');
    await user.click(screen.getByRole('button', { name: 'Actions for A' }));
    expect(await screen.findByRole('menuitem', { name: 'Move up' })).toHaveAttribute(
      'aria-disabled',
      'true',
    );
    expect(onMove).not.toHaveBeenCalled();
  });
});

describe('Kanban renderItemContextMenu', () => {
  function setupCustom(options: { disabled?: boolean } = {}) {
    const onMove = vi.fn();
    const opened = vi.fn();
    render(
      <Kanban
        columns={columns}
        disabled={options.disabled}
        canReorder={() => true}
        onMove={onMove}
        columnClassName="kanban-test-column"
        itemClassName="kanban-test-card"
        renderItem={(item) => <button type="button">{item.title}</button>}
        renderItemMenu={(item) => <MenuItem>Built-in {item.title}</MenuItem>}
        renderItemContextMenu={(item, menu) => (
          <Menu open={menu.open} onOpenChange={menu.onOpenChange}>
            <MenuContent anchor={menu.anchor}>
              <MenuItem
                disabled={!menu.canMoveDown}
                onClick={() => {
                  menu.moveBy(1);
                }}
              >
                Down {item.title}
              </MenuItem>
              <MenuItem
                onClick={() => {
                  menu.move('done', 0);
                }}
              >
                Finish {item.title}
              </MenuItem>
              <MenuItem
                onClick={() => {
                  opened(item.id, menu.anchor?.getBoundingClientRect());
                }}
              >
                Anchor {item.title}
              </MenuItem>
            </MenuContent>
          </Menu>
        )}
        itemLabel={(id) => id.toUpperCase()}
        columnLabel={(id) => columns.find((c) => c.id === id)?.label ?? id}
      />,
    );
    return { onMove, opened };
  }

  it('has no Actions button, no built-in menu and describes the new gestures', () => {
    setupCustom();
    expect(screen.queryByRole('button', { name: /^Actions for/ })).toBeNull();
    expect(screen.queryByRole('menu')).toBeNull();
    const help = screen.getByText(/Drag a card to move it/);
    expect(help).toHaveTextContent(/right-click/);
    expect(help).toHaveTextContent(/Shift\+F10/);
    expect(help).toHaveTextContent(/ContextMenu key/);
    expect(help).toHaveTextContent(/no Actions button/);
  });

  it('keeps the drag-over highlight over a caller column background', () => {
    const over = columnClasses(true, 'bg-col').split(' ');
    expect(over).toContain('bg-selected');
    expect(over).not.toContain('bg-col');
    expect(columnClasses(false, 'bg-col').split(' ')).toContain('bg-col');
  });

  it('applies columnClassName and itemClassName', () => {
    setupCustom();
    expect(screen.getByRole('region', { name: 'To do' })).toHaveClass('kanban-test-column');
    expect(screen.getByText('Alpha').closest('[data-kanban-item]')).toHaveClass('kanban-test-card');
  });

  it('opens the slot on right-click at the cursor and runs move actions', async () => {
    const { onMove, opened } = setupCustom();
    const user = userEvent.setup();
    fireEvent.contextMenu(screen.getByText('Beta'), { clientX: 120, clientY: 80 });
    expect(await screen.findByRole('menu')).toBeInTheDocument();
    expect(screen.queryByRole('menuitem', { name: 'Built-in Beta' })).toBeNull();
    await user.click(screen.getByRole('menuitem', { name: 'Anchor Beta' }));
    expect(opened).toHaveBeenCalledWith('b', expect.objectContaining({ left: 120, top: 80 }));
    fireEvent.contextMenu(screen.getByText('Beta'), { clientX: 10, clientY: 20 });
    await user.click(await screen.findByRole('menuitem', { name: 'Down Beta' }));
    expect(onMove).toHaveBeenCalledExactlyOnceWith({
      itemId: 'b',
      from: 'todo',
      to: 'todo',
      beforeId: null,
      afterId: 'c',
    });
  });

  it('moves to another column through move()', async () => {
    const { onMove } = setupCustom();
    const user = userEvent.setup();
    fireEvent.contextMenu(screen.getByText('Alpha'));
    await user.click(await screen.findByRole('menuitem', { name: 'Finish Alpha' }));
    expect(onMove).toHaveBeenCalledExactlyOnceWith({
      itemId: 'a',
      from: 'todo',
      to: 'done',
      beforeId: null,
      afterId: null,
    });
  });

  it.each([
    ['Shift+F10', { key: 'F10', shiftKey: true }],
    ['ContextMenu', { key: 'ContextMenu' }],
  ])('opens the slot with %s from the focused control', async (_name, key) => {
    setupCustom();
    const control = screen.getByRole('button', { name: 'Gamma' });
    control.focus();
    fireEvent.keyDown(control, key);
    expect(await screen.findByRole('menuitem', { name: 'Anchor Gamma' })).toBeInTheDocument();
  });

  it('does not re-anchor or re-open on a contextmenu event inside the open menu', async () => {
    const { opened } = setupCustom();
    const user = userEvent.setup();
    fireEvent.contextMenu(screen.getByText('Alpha'), { clientX: 40, clientY: 50 });
    const item = await screen.findByRole('menuitem', { name: 'Anchor Alpha' });
    fireEvent.contextMenu(item, { clientX: 300, clientY: 400 });
    await user.click(screen.getByRole('menuitem', { name: 'Anchor Alpha' }));
    expect(opened).toHaveBeenCalledWith('a', expect.objectContaining({ left: 40, top: 50 }));
  });

  it('does not start a drag from a press inside the portalled menu', async () => {
    setupCustom();
    fireEvent.contextMenu(screen.getByText('Alpha'));
    const item = await screen.findByRole('menuitem', { name: 'Anchor Alpha' });
    fireEvent.mouseDown(item, { button: 0, clientX: 10, clientY: 10 });
    fireEvent.mouseMove(item, { clientX: 60, clientY: 10 });
    expect(document.querySelector('[aria-live="assertive"]')).not.toHaveTextContent('Picked up');
  });

  it('stays closed when the board is disabled', () => {
    setupCustom({ disabled: true });
    fireEvent.contextMenu(screen.getByText('Alpha'));
    expect(screen.queryByRole('menu')).toBeNull();
  });

  it('keeps the Actions button and built-in menu without the prop', async () => {
    setup();
    const user = userEvent.setup();
    expect(screen.queryByText(/no Actions button/)).toBeNull();
    await user.click(screen.getByRole('button', { name: 'Actions for A' }));
    expect(await screen.findByRole('menuitem', { name: 'Open Alpha' })).toBeInTheDocument();
  });
});

describe('Kanban touchMenuTrigger (OS3e)', () => {
  function setupTouch(touchMenuTrigger: boolean) {
    const onMove = vi.fn();
    render(
      <Kanban
        columns={columns}
        canReorder={() => true}
        onMove={onMove}
        touchMenuTrigger={touchMenuTrigger}
        renderItem={(item) => <span>{item.title}</span>}
        renderItemContextMenu={(item, menu) => (
          <Menu open={menu.open} onOpenChange={menu.onOpenChange}>
            <MenuContent anchor={menu.anchor}>
              <MenuItem
                onClick={() => {
                  menu.move('done', 0);
                }}
              >
                Finish {item.title}
              </MenuItem>
            </MenuContent>
          </Menu>
        )}
        itemLabel={(id) => id.toUpperCase()}
        columnLabel={(id) => id}
      />,
    );
    return onMove;
  }

  it('shows no more button unless asked', () => {
    setupTouch(false);
    expect(screen.queryByRole('button', { name: /^More actions for/ })).toBeNull();
  });

  it('opens the existing menu from the more button, runs an item and starts no drag', async () => {
    const onMove = setupTouch(true);
    const user = userEvent.setup();
    const more = screen.getByRole('button', { name: 'More actions for B' });
    expect(more).toHaveClass('size-11');
    expect(more).toHaveAttribute('data-no-drag');
    await user.click(more);
    await user.click(await screen.findByRole('menuitem', { name: 'Finish Beta' }));
    expect(onMove).toHaveBeenCalledExactlyOnceWith(
      expect.objectContaining({ itemId: 'b', to: 'done' }),
    );
    expect(document.querySelector('[data-slot="kanban-card-overlay"]')).toBeNull();
  });
});
