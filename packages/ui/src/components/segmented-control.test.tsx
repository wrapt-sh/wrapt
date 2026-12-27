import { render, screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { useState } from 'react';
import { describe, expect, it, vi } from 'vitest';
import { SegmentedControl } from './segmented-control';

const OPTIONS = [
  { value: 'chat', label: 'Chat', icon: <svg data-testid="chat-icon" /> },
  { value: 'console', label: 'Console' },
  { value: 'files', label: 'Files', disabled: true },
  { value: 'more', label: 'More' },
];

function Controlled({ onChange }: { onChange?: (value: string) => void }) {
  const [value, setValue] = useState('chat');
  return (
    <SegmentedControl
      label="View"
      options={OPTIONS}
      value={value}
      onValueChange={(next) => {
        onChange?.(next);
        setValue(next);
      }}
    />
  );
}

describe('SegmentedControl', () => {
  it('is a named group of aria-pressed buttons', () => {
    render(<Controlled />);
    expect(screen.getByRole('group', { name: 'View' })).toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Chat' })).toHaveAttribute('aria-pressed', 'true');
    expect(screen.getByRole('button', { name: 'Console' })).toHaveAttribute(
      'aria-pressed',
      'false',
    );
    expect(screen.getByTestId('chat-icon')).toBeInTheDocument();
  });

  it('reports a click and ignores disabled options', async () => {
    const onChange = vi.fn();
    render(<Controlled onChange={onChange} />);
    await userEvent.click(screen.getByRole('button', { name: 'Console' }));
    expect(onChange).toHaveBeenCalledWith('console');
    expect(screen.getByRole('button', { name: 'Console' })).toHaveAttribute('aria-pressed', 'true');
    await userEvent.click(screen.getByRole('button', { name: 'Files' }));
    expect(onChange).toHaveBeenCalledTimes(1);
  });

  it('moves focus with arrow keys, wrapping and skipping disabled options', async () => {
    render(<Controlled />);
    screen.getByRole('button', { name: 'Chat' }).focus();
    await userEvent.keyboard('{ArrowRight}');
    expect(screen.getByRole('button', { name: 'Console' })).toHaveFocus();
    await userEvent.keyboard('{ArrowRight}');
    expect(screen.getByRole('button', { name: 'More' })).toHaveFocus();
    await userEvent.keyboard('{ArrowRight}');
    expect(screen.getByRole('button', { name: 'Chat' })).toHaveFocus();
    await userEvent.keyboard('{ArrowLeft}');
    expect(screen.getByRole('button', { name: 'More' })).toHaveFocus();
    await userEvent.keyboard('{Home}');
    expect(screen.getByRole('button', { name: 'Chat' })).toHaveFocus();
    await userEvent.keyboard('{End}');
    expect(screen.getByRole('button', { name: 'More' })).toHaveFocus();
    // Moving focus does not change the value.
    expect(screen.getByRole('button', { name: 'Chat' })).toHaveAttribute('aria-pressed', 'true');
  });
});
