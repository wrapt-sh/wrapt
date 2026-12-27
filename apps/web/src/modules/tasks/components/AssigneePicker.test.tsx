import { render as renderView, type RenderOptions } from '@testing-library/react';
import type { ReactNode } from 'react';
import { TaskPeopleProvider } from './story-people';
import { storyTeammate } from './story-people';
import { storyViewer } from './story-data';
import { screen, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { describe, expect, it, vi } from 'vitest';
import { AssigneePicker, type AssigneePickerProps } from './AssigneePicker';

describe('Assignee adapter', () => {
  it('offers Unassigned, Me and deduplicated loaded people, with known names and a disabled state', async () => {
    const user = userEvent.setup();
    const onChange = vi.fn();
    const props: AssigneePickerProps = {
      value: null,
      onChange,
      viewer: storyViewer,
      knownPeople: [
        { id: storyTeammate.id },
        { id: storyTeammate.id, name: 'Tom Reed' },
        { id: storyTeammate.id },
      ],
      label: 'Assignee',
      disabled: false,
    };
    const { rerender } = render(<AssigneePicker {...props} />);
    const picker = within(screen.getByRole('group', { name: 'Assignee' }));
    expect(picker.getAllByRole('button')).toHaveLength(3);
    await user.click(await picker.findByRole('button', { name: storyTeammate.display_name }));
    expect(onChange).toHaveBeenLastCalledWith(storyTeammate.id);
    await user.click(picker.getByRole('button', { name: 'Me' }));
    expect(onChange).toHaveBeenLastCalledWith(storyViewer.id);
    await user.click(picker.getByRole('button', { name: 'Unassigned' }));
    expect(onChange).toHaveBeenLastCalledWith(null);
    rerender(<AssigneePicker {...props} disabled />);
    for (const button of picker.getAllByRole('button')) expect(button).toBeDisabled();
  });
});

function render(ui: ReactNode, options?: RenderOptions) {
  return renderView(ui, { wrapper: TaskPeopleProvider, ...options });
}
