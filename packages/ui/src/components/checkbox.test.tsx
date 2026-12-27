import { render, screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { createRef, useState } from 'react';
import { describe, expect, it, vi } from 'vitest';
import { Checkbox } from './checkbox';

describe('Checkbox', () => {
  it('uses an associated label and toggles from the keyboard with Space', async () => {
    const user = userEvent.setup();
    const change = vi.fn();
    render(
      <>
        <Checkbox id="select" onCheckedChange={change} />
        <label htmlFor="select">Select task</label>
      </>,
    );
    const checkbox = screen.getByRole('checkbox', { name: 'Select task' });
    expect(checkbox).not.toBeChecked();
    await user.tab();
    expect(checkbox).toHaveFocus();
    await user.keyboard(' ');
    expect(checkbox).toBeChecked();
    expect(change).toHaveBeenCalledWith(true, expect.anything());
    await user.click(screen.getByText('Select task'));
    expect(checkbox).not.toBeChecked();
  });

  it('supports a controlled value, aria-label, aria-invalid and a ref', async () => {
    const user = userEvent.setup();
    const ref = createRef<HTMLSpanElement>();
    function Controlled() {
      const [checked, setChecked] = useState(true);
      return (
        <Checkbox
          ref={ref}
          checked={checked}
          onCheckedChange={setChecked}
          aria-label="Select task"
          aria-invalid
        />
      );
    }
    render(<Controlled />);
    const checkbox = screen.getByRole('checkbox', { name: 'Select task' });
    expect(ref.current).toBe(checkbox);
    expect(checkbox).toHaveAttribute('aria-invalid', 'true');
    expect(checkbox).toBeChecked();
    await user.click(checkbox);
    expect(checkbox).not.toBeChecked();
  });

  it('exposes indeterminate state accessibly', () => {
    render(<Checkbox aria-label="Select all tasks" indeterminate />);
    expect(screen.getByRole('checkbox')).toBePartiallyChecked();
  });

  it('ignores clicks and Space when disabled', async () => {
    const user = userEvent.setup();
    const change = vi.fn();
    render(<Checkbox aria-label="Select task" disabled onCheckedChange={change} />);
    const checkbox = screen.getByRole('checkbox');
    expect(checkbox).toHaveAttribute('aria-disabled', 'true');
    await user.click(checkbox);
    await user.tab();
    await user.keyboard(' ');
    expect(checkbox).not.toBeChecked();
    expect(change).not.toHaveBeenCalled();
  });
});
