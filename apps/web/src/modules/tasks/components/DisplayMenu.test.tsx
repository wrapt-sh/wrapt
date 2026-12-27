import { render, screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { describe, expect, it, vi } from 'vitest';
import DisplayMenu from './DisplayMenu';

describe('Display menu without the Project property (PJ8d)', () => {
  it('does not offer Group by Project', async () => {
    const onChange = vi.fn();
    const user = userEvent.setup();
    render(<DisplayMenu state={{ view: 'list' }} onChange={onChange} />);
    await user.click(screen.getByRole('button', { name: 'Display' }));
    await user.click(await screen.findByRole('combobox', { name: 'Group by' }));
    expect(await screen.findByRole('option', { name: 'Parent' })).toBeVisible();
    expect(screen.queryByRole('option', { name: 'Project' })).toBeNull();
  });

  it('does not offer the Project property and writes the rest of the list', async () => {
    const onChange = vi.fn();
    const user = userEvent.setup();
    render(<DisplayMenu state={{}} onChange={onChange} />);
    await user.click(screen.getByRole('button', { name: 'Display' }));
    expect(await screen.findByRole('checkbox', { name: 'Priority' })).toBeChecked();
    expect(screen.queryByRole('checkbox', { name: 'Project' })).toBeNull();
    await user.click(screen.getByRole('checkbox', { name: 'Assignee' }));
    expect(onChange).toHaveBeenCalledWith({ props: 'priority,type,labels,due' });
  });
});
