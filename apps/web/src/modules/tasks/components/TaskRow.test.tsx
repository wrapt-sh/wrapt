import { render as renderView, type RenderOptions } from '@testing-library/react';
import type { ReactNode } from 'react';
import { TaskPeopleProvider } from './story-people';
import { fireEvent, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { describe, expect, it, vi } from 'vitest';
import { TaskRowView } from './TaskRow';
import { storyClock, storyRows, storyTypes, storyViewer } from './story-data';

/** Makes the phone query match (modules may not import the shell's test helper). Returns the restore. */
function mockPhone(): () => void {
  const original = window.matchMedia.bind(window);
  window.matchMedia = (query: string) =>
    ({
      matches: query === '(max-width: 767px)',
      media: query,
      addEventListener: () => undefined,
      removeEventListener: () => undefined,
    }) as unknown as MediaQueryList;
  return () => {
    window.matchMedia = original;
  };
}

const first = storyRows[0];
if (!first) throw new Error('Missing task fixture');
const task = { ...first, parent: 'T-10', created_at: '2026-10-20T23:30:00Z' };
function setup(patch: Partial<typeof task> = {}) {
  const onOpen = vi.fn();
  const onMove = vi.fn();
  const rendered = render(
    <TaskRowView
      task={{ ...task, ...patch }}
      viewer={storyViewer}
      types={storyTypes}
      {...storyClock}
      manual
      onMove={onMove}
      onOpen={onOpen}
    />,
  );
  return { ...rendered, onOpen, onMove };
}

describe('Task row fidelity (D38)', () => {
  it('renders the row anatomy, parent, coloured type, short due date and avatar', async () => {
    const { container } = setup();
    const row = container.querySelector('[data-task-key]');
    expect(row).toHaveClass('h-10', 'gap-2.5', 'border-b', 'px-6', 'hover:bg-hover');
    expect(screen.getByRole('img', { name: 'High' })).toBeInTheDocument();
    expect(screen.getByText('T-1')).toHaveClass(
      'w-16',
      'text-sm',
      'font-medium',
      'tabular-nums',
      'text-fg-3',
      'group-hover/task-row:text-fg-2',
      'group-data-[highlighted=true]/task-row:text-fg-2',
    );
    expect(screen.getByRole('img', { name: 'To do' })).toBeInTheDocument();
    expect(screen.getByRole('link', { name: task.title })).toHaveClass('font-medium');
    expect(screen.getByLabelText('Parent T-10')).toHaveTextContent('T-10');
    expect(screen.getByText('Development')).toHaveClass('rounded-full', 'h-5');
    expect(screen.getByText('Development').querySelector('[aria-hidden]')).toHaveStyle({
      backgroundColor: 'var(--s1)',
    });
    expect(screen.getByText('Oct 23')).toHaveClass(
      'w-11',
      'tabular-nums',
      'text-bad-ink',
      'group-data-[highlighted=true]/task-row:bg-surface',
      'group-hover/task-row:bg-surface',
    );
    expect(screen.getByText('Oct 23')).toHaveAccessibleName('Overdue: Oct 23');
    await waitFor(() => {
      expect(
        screen.getByRole('img', { name: 'Maya Vale' }).querySelector('[data-avatar]'),
      ).toHaveAttribute('data-initials', 'MV');
    });
    expect(screen.getByRole('img', { name: 'Maya Vale' }).parentElement).toHaveClass(
      'text-fg-3',
      'group-hover/task-row:text-fg-2',
      'group-data-[highlighted=true]/task-row:text-fg-2',
    );
    expect(row).not.toHaveTextContent(/Unassigned|\bMe\b|person-1/);
    // The context menu replaces the hover button; the row never shows a pointer or an underline.
    expect(screen.queryByRole('button', { name: /^Actions for/ })).toBeNull();
    expect(row).toHaveClass('cursor-default');
    expect(screen.getByRole('link', { name: task.title })).toHaveClass('cursor-default');
    expect(screen.getByRole('link', { name: task.title }).className).not.toMatch(
      /hover:underline|cursor-pointer/,
    );
  });

  it.each(['done', 'canceled'] as const)(
    'uses the created date for %s, in the viewer’s zone',
    (status) => {
      setup({ status });
      expect(screen.getByText('Oct 21')).toHaveAttribute('title', 'Created');
      expect(screen.getByText('Oct 21')).not.toHaveClass('text-bad-ink');
      expect(screen.queryByText('Oct 23')).toBeNull();
    },
  );

  it('uses created when there is no due date and leaves unknown created dates empty', () => {
    const { rerender } = setup({ due_date: null });
    expect(screen.getByText('Oct 21')).toHaveAttribute('title', 'Created');
    rerender(
      <TaskRowView
        task={{ ...first, due_date: null }}
        viewer={storyViewer}
        types={storyTypes}
        {...storyClock}
        manual={false}
        onMove={vi.fn()}
      />,
    );
    expect(screen.queryByRole('time')).toBeNull();
    expect(screen.queryByText('Oct 24')).toBeNull();
  });

  it.each(['right-click', 'Shift+F10', 'ContextMenu'])(
    'opens the row menu with %s from focused content',
    async (gesture) => {
      const { onOpen, onMove } = setup();
      const link = screen.getByRole('link', { name: task.title });
      link.focus();
      if (gesture === 'right-click') fireEvent.contextMenu(link);
      else
        fireEvent.keyDown(
          link,
          gesture === 'Shift+F10' ? { key: 'F10', shiftKey: true } : { key: 'ContextMenu' },
        );
      expect(await screen.findByRole('menuitem', { name: 'Open' })).toBeInTheDocument();
      expect(screen.getByRole('menuitem', { name: 'Open full page' })).toHaveAttribute(
        'href',
        '/tasks/T-1',
      );
      expect(screen.getByRole('menuitem', { name: 'Copy' })).toBeInTheDocument();
      expect(screen.getByRole('menuitem', { name: 'Move down' })).toBeInTheDocument();
      await userEvent.setup().click(screen.getByRole('menuitem', { name: 'Open' }));
      expect(onOpen).toHaveBeenCalledExactlyOnceWith(task);
      expect(onMove).not.toHaveBeenCalled();
    },
  );

  it('copies the task key from the Copy submenu of the row menu', async () => {
    const user = userEvent.setup();
    const copy = vi.spyOn(navigator.clipboard, 'writeText').mockResolvedValue();
    setup();
    fireEvent.contextMenu(screen.getByRole('link', { name: task.title }));
    await user.click(await screen.findByRole('menuitem', { name: 'Copy' }));
    fireEvent.click(await screen.findByRole('menuitem', { name: /^Copy ID/ }));
    expect(copy).toHaveBeenCalledExactlyOnceWith('T-1');
    copy.mockRestore();
  });

  it('opens the row menu at the row from the ContextMenu key on the row itself', async () => {
    setup();
    const row = document.querySelector<HTMLElement>('[data-task-key]');
    if (!row) throw new Error('Missing row');
    row.focus();
    fireEvent.keyDown(row, { key: 'ContextMenu' });
    expect(await screen.findByRole('menuitem', { name: 'Open full page' })).toBeInTheDocument();
  });
});

function render(ui: ReactNode, options?: RenderOptions) {
  return renderView(ui, { wrapper: TaskPeopleProvider, ...options });
}

describe('Task row on a phone (OS3e)', () => {
  it('has no more button on desktop', () => {
    setup();
    expect(screen.queryByRole('button', { name: /^More actions for/ })).toBeNull();
  });

  it('opens the existing context menu from a 44 px more button', async () => {
    const restore = mockPhone();
    try {
      const { onOpen } = setup();
      const more = screen.getByRole('button', { name: 'More actions for T-1' });
      expect(more).toHaveClass('size-11');
      // The title's full-row link overlay sits over the row; the button must sit above it to get taps.
      expect(more).toHaveClass('relative', 'z-10');
      await userEvent.setup().click(more);
      const menu = await screen.findByRole('menu');
      expect(menu).toBeInTheDocument();
      expect(onOpen).not.toHaveBeenCalled();
    } finally {
      restore();
    }
  });
});
