import { render, screen, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { useState } from 'react';
import { describe, expect, it, vi } from 'vitest';
import { RadioCardGroup, type RadioCardOption } from './radio-card';

const OPTIONS: RadioCardOption[] = [
  {
    value: 'local',
    title: 'On this computer',
    description: 'Agents work next to you.',
    icon: <svg data-testid="local-icon" />,
    recommended: true,
  },
  { value: 'remote', title: 'Remote host', description: 'A machine you run.' },
  {
    value: 'cloud',
    title: 'Cloud',
    disabled: true,
    disabledReason: 'Needs a public address.',
  },
  { value: 'team', title: 'My team' },
];

function Controlled({
  initial = null,
  onChange,
  options = OPTIONS,
}: {
  initial?: string | null;
  onChange?: (value: string) => void;
  options?: readonly RadioCardOption[];
}) {
  const [value, setValue] = useState<string | null>(initial);
  return (
    <RadioCardGroup
      label="Use"
      options={options}
      value={value}
      onValueChange={(next) => {
        onChange?.(next);
        setValue(next);
      }}
    />
  );
}

describe('RadioCardGroup', () => {
  it('is a named radiogroup of radios with title, description, icon and badge', () => {
    render(<Controlled initial="remote" />);
    expect(screen.getByRole('radiogroup', { name: 'Use' })).toBeInTheDocument();
    expect(screen.getAllByRole('radio')).toHaveLength(4);
    expect(screen.getByRole('radio', { name: /On this computer/ })).toHaveAttribute(
      'aria-checked',
      'false',
    );
    expect(screen.getByRole('radio', { name: /Remote host/ })).toBeChecked();
    expect(screen.getByText('Agents work next to you.')).toBeInTheDocument();
    expect(screen.getByTestId('local-icon')).toBeInTheDocument();
    expect(screen.getByText('Recommended')).toBeInTheDocument();
  });

  it('has one tab stop: the chosen card, else the first enabled card', () => {
    const { unmount } = render(<Controlled />);
    const tabbable = () =>
      screen.getAllByRole('radio').filter((r) => r.getAttribute('tabindex') === '0');
    expect(tabbable().map((r) => r.dataset['value'])).toEqual(['local']);
    unmount();
    render(<Controlled initial="team" />);
    expect(tabbable().map((r) => r.dataset['value'])).toEqual(['team']);
  });

  it('chooses on click', async () => {
    const onChange = vi.fn();
    render(<Controlled onChange={onChange} />);
    await userEvent.click(screen.getByRole('radio', { name: /Remote host/ }));
    expect(onChange).toHaveBeenCalledWith('remote');
    expect(screen.getByRole('radio', { name: /Remote host/ })).toBeChecked();
  });

  it('moves and chooses with the arrow keys, skipping disabled cards and wrapping', async () => {
    const onChange = vi.fn();
    render(<Controlled initial="local" onChange={onChange} />);
    screen.getByRole('radio', { name: /On this computer/ }).focus();
    await userEvent.keyboard('{ArrowRight}');
    expect(screen.getByRole('radio', { name: /Remote host/ })).toHaveFocus();
    expect(screen.getByRole('radio', { name: /Remote host/ })).toBeChecked();
    await userEvent.keyboard('{ArrowDown}');
    expect(screen.getByRole('radio', { name: /My team/ })).toHaveFocus();
    await userEvent.keyboard('{ArrowRight}');
    expect(screen.getByRole('radio', { name: /On this computer/ })).toHaveFocus();
    await userEvent.keyboard('{ArrowLeft}');
    expect(screen.getByRole('radio', { name: /My team/ })).toHaveFocus();
    expect(onChange).toHaveBeenLastCalledWith('team');
    await userEvent.keyboard('{Home}');
    expect(screen.getByRole('radio', { name: /On this computer/ })).toBeChecked();
    await userEvent.keyboard('{End}');
    expect(screen.getByRole('radio', { name: /My team/ })).toBeChecked();
  });

  it('keeps a disabled card on the page with its reason as its description', async () => {
    const onChange = vi.fn();
    render(<Controlled onChange={onChange} />);
    const cloud = screen.getByRole('radio', { name: /Cloud/ });
    expect(cloud).toHaveAttribute('aria-disabled', 'true');
    expect(cloud).toHaveAttribute('tabindex', '-1');
    expect(cloud).toHaveAccessibleDescription('Needs a public address.');
    expect(screen.getByText('Needs a public address.')).toBeVisible();
    await userEvent.click(cloud);
    expect(onChange).not.toHaveBeenCalled();
    expect(cloud).not.toBeChecked();
  });

  it('does not show the badge on a disabled card', () => {
    render(
      <Controlled
        options={[
          { value: 'a', title: 'A', recommended: true, disabled: true, disabledReason: 'No.' },
          { value: 'b', title: 'B' },
        ]}
      />,
    );
    expect(screen.queryByText('Recommended')).not.toBeInTheDocument();
  });

  it('shows a tag in the title row, also on a disabled card', () => {
    render(
      <Controlled
        options={[
          { value: 'a', title: 'A', tag: 'Not available here', disabled: true },
          { value: 'b', title: 'B' },
        ]}
      />,
    );
    const a = screen.getByRole('radio', { name: /A/ });
    expect(within(a).getByText('Not available here')).toBeVisible();
    const tabbable = screen.getAllByRole('radio').filter((r) => r.getAttribute('tabindex') === '0');
    expect(tabbable.map((r) => r.dataset['value'])).toEqual(['b']);
  });

  it('hears the keys on the radios: the group has no key handler of its own', async () => {
    const onChange = vi.fn();
    render(<Controlled initial="remote" onChange={onChange} />);
    const group = screen.getByRole('radiogroup', { name: 'Use' });
    group.focus();
    await userEvent.keyboard('{ArrowRight}');
    expect(onChange).not.toHaveBeenCalled();
    screen.getByRole('radio', { name: /Remote host/ }).focus();
    await userEvent.keyboard('{ArrowRight}');
    expect(onChange).toHaveBeenCalledWith('team');
  });

  it('uses a custom badge text', () => {
    render(
      <Controlled
        options={[{ value: 'a', title: 'A', recommended: true, recommendedLabel: 'Suggested' }]}
      />,
    );
    expect(screen.getByText('Suggested')).toBeInTheDocument();
  });
});
