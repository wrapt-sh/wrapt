import { render, screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { describe, expect, it, vi } from 'vitest';
import { panelStoryTask } from './task-panel-story-data';
import { storyTypes, storyViewer } from './story-data';
import { TaskPeopleProvider } from './story-people';
import { TaskPropertiesSidebar } from './TaskPropertiesSidebar';

describe('TaskPropertiesSidebar layout', () => {
  it('stacks the rows in the rail', () => {
    render(
      <TaskPropertiesSidebar
        task={panelStoryTask}
        types={storyTypes}
        viewer={storyViewer}
        disabled={false}
        onApply={vi.fn()}
      />,
      { wrapper: TaskPeopleProvider },
    );
    const list = document.querySelector('dl[aria-label="Task properties"]');
    expect(list).toHaveClass('flex-col');
    expect(list).not.toHaveClass('grid');
  });

  it('lays the rows out in two columns on a narrow window', () => {
    render(
      <TaskPropertiesSidebar
        task={panelStoryTask}
        types={storyTypes}
        viewer={storyViewer}
        disabled={false}
        onApply={vi.fn()}
        grid
      />,
      { wrapper: TaskPeopleProvider },
    );
    const list = document.querySelector('dl[aria-label="Task properties"]');
    expect(list).toHaveClass('grid', 'grid-cols-2');
    expect(list).not.toHaveClass('flex-col');
  });

  it('opens the shared picker in a popover and reports the pick', async () => {
    const onApply = vi.fn();
    const user = userEvent.setup();
    render(
      <TaskPropertiesSidebar
        task={panelStoryTask}
        types={storyTypes}
        viewer={storyViewer}
        disabled={false}
        onApply={onApply}
      />,
      { wrapper: TaskPeopleProvider },
    );
    await user.click(screen.getByRole('button', { name: /^Set priority:/ }));
    expect(await screen.findByRole('listbox')).toBeInTheDocument();
    await user.click(await screen.findByRole('option', { name: /Urgent/ }));
    expect(onApply).toHaveBeenCalledWith(expect.objectContaining({ priority: 'urgent' }));
  });

  it('opens the popover the host asks for', async () => {
    render(
      <TaskPropertiesSidebar
        task={panelStoryTask}
        types={storyTypes}
        viewer={storyViewer}
        disabled={false}
        onApply={vi.fn()}
        openProperty="Status"
        onOpenProperty={vi.fn()}
      />,
      { wrapper: TaskPeopleProvider },
    );
    expect(await screen.findByRole('listbox')).toBeInTheDocument();
  });
});
