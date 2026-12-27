import { render, screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { useState } from 'react';
import { describe, expect, it } from 'vitest';
import { runAxe } from '@/test/axe';
import { PasswordField } from './PasswordField';

function Harness({ error, initial = '' }: { error?: string; initial?: string }) {
  const [value, setValue] = useState(initial);
  return (
    <PasswordField
      id="pw"
      label="New password"
      value={value}
      onChange={setValue}
      {...(error === undefined ? {} : { error })}
    />
  );
}

describe('PasswordField', () => {
  it('is a labelled password input that hides what is typed', async () => {
    render(<Harness />);
    const input = screen.getByLabelText('New password');
    expect(input).toHaveAttribute('type', 'password');
    expect(input).toHaveAttribute('autocomplete', 'new-password');
    await userEvent.type(input, 'secret');
    expect(input).toHaveValue('secret');
  });

  it('shows and hides the password with the toggle', async () => {
    render(<Harness initial="correct horse" />);
    const input = screen.getByLabelText('New password');
    await userEvent.click(screen.getByRole('button', { name: 'Show password' }));
    expect(input).toHaveAttribute('type', 'text');
    const hide = screen.getByRole('button', { name: 'Hide password' });
    expect(hide).toHaveAttribute('aria-pressed', 'true');
    await userEvent.click(hide);
    expect(input).toHaveAttribute('type', 'password');
  });

  it('updates the strength hint as the person types', async () => {
    render(<Harness />);
    expect(screen.getByText('At least 12 characters')).toBeVisible();
    await userEvent.type(screen.getByLabelText('New password'), 'short');
    expect(screen.getByText('Too short: use at least 12 characters')).toBeVisible();
    await userEvent.type(screen.getByLabelText('New password'), 'enough1');
    expect(screen.getByText('Fine')).toBeVisible();
    await userEvent.type(screen.getByLabelText('New password'), 'xxxx');
    expect(screen.getByText('Strong')).toBeVisible();
  });

  it('points the input at the hint', () => {
    render(<Harness />);
    const input = screen.getByLabelText('New password');
    const hint = document.getElementById(input.getAttribute('aria-describedby') ?? '');
    expect(hint).toHaveTextContent('At least 12 characters');
    expect(hint).toHaveAttribute('aria-live', 'polite');
  });

  it('shows a server error as an alert, marks the input invalid and describes it', () => {
    render(<Harness error="That password is too common. Choose another." />);
    const input = screen.getByLabelText('New password');
    expect(input).toHaveAttribute('aria-invalid', 'true');
    const alert = screen.getByRole('alert');
    expect(alert).toHaveTextContent('That password is too common. Choose another.');
    expect(input.getAttribute('aria-describedby')?.split(' ')).toContain(alert.id);
  });

  it('has no axe violations', async () => {
    const { container } = render(<Harness error="Nope" />);
    expect(await runAxe(container)).toEqual([]);
  });
});
