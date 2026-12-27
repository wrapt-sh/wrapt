import { render as renderView, type RenderOptions } from '@testing-library/react';
import type { ReactNode } from 'react';
import { TaskPeopleProvider } from './story-people';
import { fireEvent, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { onlineManager } from '@tanstack/react-query';
import { describe, expect, it, vi } from 'vitest';
import { TaskCard } from './TaskCard';
import { TaskRowView } from './TaskRow';
import { TaskBoardView } from './TaskBoard';
import { storyClock, storyRows, storyTypes, storyViewer } from './story-data';

describe('Task summary presentation (B2)', () => {
  it.each(['card', 'row'])('shows a minimal named lock on the restricted %s only', (kind) => {
    const row = storyRows[0];
    if (!row) throw new Error('Missing story row');
    const view = (visibility: 'org' | 'restricted') =>
      kind === 'card' ? (
        <TaskCard
          task={{ ...row, visibility }}
          viewer={storyViewer}
          types={storyTypes}
          {...storyClock}
        />
      ) : (
        <TaskRowView
          task={{ ...row, visibility }}
          viewer={storyViewer}
          types={storyTypes}
          {...storyClock}
          manual={false}
          onMove={() => undefined}
        />
      );
    const { rerender } = render(view('restricted'));
    const lock = screen.getByRole('img', { name: 'Restricted' });
    const key = screen.getByText('T-1');
    expect(key).toContainElement(lock);
    expect(key).toHaveClass('text-sm', 'font-medium', 'text-fg-3', 'tabular-nums');
    expect(key).not.toHaveClass('font-mono');
    rerender(view('org'));
    expect(screen.queryByRole('img', { name: 'Restricted' })).toBeNull();
  });
  it('disables every board mutation control while offline and preserves task links', () => {
    onlineManager.setOnline(false);
    try {
      render(
        <TaskBoardView
          buckets={[{ key: 'todo', count: storyRows.length, items: storyRows }]}
          viewer={storyViewer}
          types={storyTypes}
          {...storyClock}
          manual={false}
          paging={() => ({ more: false, loading: false, error: null, load: () => undefined })}
          onMove={() => undefined}
          onOpenList={() => undefined}
          onNewTask={() => undefined}
        />,
      );
      expect(screen.queryByRole('button', { name: 'Move T-1' })).toBeNull();
      // No hover Actions button exists; offline, the context menu does not open either.
      expect(screen.queryByRole('button', { name: /^Actions for/ })).toBeNull();
      fireEvent.contextMenu(screen.getByRole('link', { name: 'Make onboarding easier to follow' }));
      expect(screen.queryByRole('menu')).toBeNull();
      expect(screen.getByRole('button', { name: 'New task in To do' })).toBeDisabled();
      expect(
        screen.getByRole('link', { name: 'Make onboarding easier to follow' }),
      ).toBeInTheDocument();
    } finally {
      onlineManager.setOnline(true);
    }
  });
  it('renders a summary without reading an entity, with overdue, blocked and sub-task meaning', async () => {
    const task = storyRows[0];
    if (!task) throw new Error('Missing story row');
    render(
      <TaskCard
        task={{ ...task, parent: 'T-10' }}
        viewer={storyViewer}
        types={storyTypes}
        {...storyClock}
      />,
    );
    expect(screen.getByText('T-1')).toBeInTheDocument();
    expect(screen.getByRole('link', { name: task.title })).toHaveAttribute('href', '/tasks/T-1');
    await waitFor(() => {
      expect(
        screen.getByRole('img', { name: 'Maya Vale' }).querySelector('[data-avatar]'),
      ).toHaveAttribute('data-initials', 'MV');
    });
    expect(screen.queryByText(/Unassigned|^Me$|person-1/)).toBeNull();
    expect(screen.getByText('T-1')).toHaveClass('text-fg-3', 'tabular-nums', 'font-medium');
    expect(screen.getByText('Development')).toHaveClass(
      'h-5',
      'rounded-full',
      'text-xs',
      'font-medium',
    );
    expect(screen.getByText('Development').querySelector('[aria-hidden]')).toHaveStyle({
      backgroundColor: 'var(--s1)',
    });
    expect(screen.getByRole('img', { name: 'High' }).parentElement).toHaveClass(
      'h-5',
      'min-w-5',
      'rounded-[5px]',
      'inset-ring-line-2',
    );
    expect(screen.getByLabelText('Parent T-10')).toHaveTextContent('T-10');
    expect(screen.getByText('Development')).toBeInTheDocument();
    expect(screen.getByText('Product')).toBeInTheDocument();
    expect(screen.getByRole('img', { name: 'High' })).toBeInTheDocument();
    expect(screen.getByRole('img', { name: 'Blocked' })).toBeInTheDocument();
    expect(screen.getByLabelText('3 of 5 sub-tasks done')).toHaveTextContent('3/5');
    expect(screen.getByText('Oct 23')).toHaveAttribute('title', 'Overdue');
    expect(screen.getByText('Oct 23')).toHaveClass('text-bad-ink');
  });

  it('has no underline on hover and no pointer cursor, and shows no Actions button', () => {
    const task = storyRows[0];
    if (!task) throw new Error('Missing task fixture');
    const { container } = render(
      <TaskCard task={task} viewer={storyViewer} types={storyTypes} {...storyClock} />,
    );
    const link = screen.getByRole('link', { name: task.title });
    expect(link).toHaveClass('cursor-default');
    expect(container.innerHTML).not.toMatch(/hover:underline|cursor-pointer|Actions for/);
  });

  it('opens the whole card and preserves modified and middle-click task links', async () => {
    const task = storyRows[0];
    if (!task) throw new Error('Missing task fixture');
    const onOpen = vi.fn();
    const { container } = render(
      <TaskCard
        task={task}
        viewer={storyViewer}
        types={storyTypes}
        {...storyClock}
        onOpen={onOpen}
      />,
    );
    await userEvent.setup().click(screen.getByRole('link', { name: task.title }));
    expect(onOpen).toHaveBeenCalledExactlyOnceWith(task);
    onOpen.mockClear();
    const link = screen.getByRole('link', { name: task.title });
    expect(link).toHaveClass('after:absolute', 'after:inset-0');
    link.focus();
    await userEvent.setup().keyboard('{Enter}');
    expect(onOpen).toHaveBeenCalledExactlyOnceWith(task);
    onOpen.mockClear();
    fireEvent.click(link, { ctrlKey: true });
    fireEvent.click(link, { metaKey: true });
    fireEvent.click(link, { button: 1 });
    expect(onOpen).not.toHaveBeenCalled();
    expect(container.querySelector('[data-task-key]')).toHaveClass('gap-2');
  });

  it('honours Display properties, shows no unassigned avatar, and keeps Suggested', () => {
    const task = storyRows[1];
    if (!task) throw new Error('Missing task fixture');
    render(
      <TaskCard
        task={{ ...task, status: 'suggested' }}
        viewer={storyViewer}
        types={storyTypes}
        {...storyClock}
        properties={[]}
      />,
    );
    expect(screen.getByText('Suggested')).toBeInTheDocument();
    expect(screen.queryByRole('img')).toBeNull();
    expect(screen.queryByText('Development')).toBeNull();
    expect(screen.queryByText('Product')).toBeNull();
    expect(screen.queryByText('Unassigned')).toBeNull();
  });

  it('uses the viewer’s calendar day and never marks a completed task overdue', () => {
    const row = storyRows[0];
    if (!row) throw new Error('Missing story row');
    const { rerender } = render(
      <TaskCard
        task={{ ...row, due_date: '2026-10-23' }}
        viewer={storyViewer}
        types={storyTypes}
        now={new Date('2026-10-24T00:30:00Z')}
        zone="America/Los_Angeles"
      />,
    );
    expect(screen.getByText('Oct 23')).toHaveAttribute('title', 'Due');
    rerender(
      <TaskCard
        task={{ ...row, status: 'done' }}
        viewer={storyViewer}
        types={storyTypes}
        {...storyClock}
      />,
    );
    expect(screen.getByText('Oct 23')).toHaveAttribute('title', 'Due');
    expect(screen.getByText('Oct 23')).not.toHaveClass('text-bad-ink');
  });

  it('column + sends its status to the creation callback', async () => {
    const onNewTask = vi.fn();
    render(
      <TaskBoardView
        buckets={[{ key: 'todo', count: storyRows.length, items: storyRows }]}
        viewer={storyViewer}
        types={storyTypes}
        {...storyClock}
        manual={false}
        paging={() => ({ more: false, loading: false, error: null, load: () => undefined })}
        onMove={() => undefined}
        onOpenList={() => undefined}
        onNewTask={onNewTask}
      />,
    );
    const user = userEvent.setup();
    const column = screen.getByRole('region', { name: 'In review' });
    expect(within(column).getByRole('img', { name: 'In review' })).toBeInTheDocument();
    expect(within(column).getByRole('heading')).toHaveClass('h-7.5', 'text-base', 'font-medium');
    expect(within(column).getByText('0')).toHaveClass('font-mono', 'text-2xs', 'text-fg-2');
    expect(within(column).getByText('Drop a task here')).toHaveClass('text-fg-2');
    expect(within(column).getByRole('button')).toHaveClass('size-5.5');
    await user.click(screen.getByRole('button', { name: 'New task in In review' }));
    expect(onNewTask).toHaveBeenCalledWith({ status: 'in_review' });
  });
});

describe('Task project property removed (PJ8d)', () => {
  const row = storyRows[0];
  if (!row) throw new Error('Missing story row');
  // A payload from an older server still carries project_id: nothing of it is shown, even with
  // `project` still in a saved property list.
  const legacy = { ...row, project_id: 'project-1' } as typeof row;
  const props = { task: legacy, viewer: storyViewer, types: storyTypes, ...storyClock };
  const views = {
    card: () => <TaskCard {...props} properties={['priority', 'type', 'project']} />,
    row: () => (
      <TaskRowView
        {...props}
        properties={['priority', 'type', 'project']}
        manual={false}
        onMove={() => undefined}
      />
    ),
  };
  it.each(['card', 'row'] as const)('shows no project chip on the %s', (kind) => {
    render(views[kind]());
    expect(screen.queryByTitle('Project')).toBeNull();
    expect(document.body).not.toHaveTextContent('project-1');
  });
});

function render(ui: ReactNode, options?: RenderOptions) {
  return renderView(ui, { wrapper: TaskPeopleProvider, ...options });
}
