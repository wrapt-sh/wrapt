import { render, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { useState } from 'react';
import { describe, expect, it, vi } from 'vitest';
import { TagCombobox } from './TagCombobox';
import type { LabelRef } from '../types';

const catalog: LabelRef[] = [
  { id: '0192f3a0-0000-7000-8000-0000000000a1', name: 'frontend', color: '#3b82f6' },
  { id: '0192f3a0-0000-7000-8000-0000000000a2', name: 'backend', color: '#10b981' },
  { id: '0192f3a0-0000-7000-8000-0000000000a3', name: 'Customer', color: '#f59e0b' },
];

function Wrapt({
  initial = [],
  canCreate = true,
  onChange,
}: {
  initial?: string[];
  canCreate?: boolean;
  onChange?: (names: string[]) => void;
}) {
  const [value, setValue] = useState<string[]>(initial);
  return (
    <TagCombobox
      catalog={catalog}
      value={value}
      canCreate={canCreate}
      onChange={(next) => {
        setValue(next);
        onChange?.(next);
      }}
    />
  );
}

const input = () => screen.getByRole('combobox', { name: 'Tags' });
const options = async () => within(await screen.findByRole('listbox')).getAllByRole('option');

describe('TagCombobox', () => {
  it('shows the chips with remove buttons, and x removes one', async () => {
    const user = userEvent.setup();
    const change = vi.fn();
    render(<Wrapt initial={['frontend', 'backend']} onChange={change} />);
    expect(screen.getByText('frontend')).toBeInTheDocument();
    await user.click(screen.getByRole('button', { name: 'Remove frontend' }));
    expect(change).toHaveBeenLastCalledWith(['backend']);
    expect(screen.queryByRole('button', { name: 'Remove frontend' })).toBeNull();
  });

  it('search filters the options, case-insensitively', async () => {
    const user = userEvent.setup();
    render(<Wrapt />);
    await user.click(input());
    expect(await options()).toHaveLength(3);
    await user.type(input(), 'CUST');
    // Only Customer matches; a partial name also offers to create it.
    await waitFor(async () => {
      const names = (await options()).map((option) => option.textContent);
      expect(names).toHaveLength(2);
    });
    const names = (await options()).map((option) => option.textContent);
    expect(names[0]).toContain('Customer');
    expect(names[1]).toContain('Create tag "CUST"');
  });

  it('arrow keys and Enter select an option, and selected options are marked', async () => {
    const user = userEvent.setup();
    const change = vi.fn();
    render(<Wrapt onChange={change} />);
    await user.click(input());
    await screen.findByRole('listbox');
    await user.keyboard('{ArrowDown}{ArrowDown}{Enter}');
    expect(change).toHaveBeenCalledTimes(1);
    const picked = change.mock.calls[0]?.[0] as string[];
    expect(picked).toHaveLength(1);
    await waitFor(() => {
      expect(screen.getByRole('button', { name: `Remove ${picked[0] ?? ''}` })).toBeInTheDocument();
    });
    const marked = (await options()).filter((o) => o.getAttribute('aria-selected') === 'true');
    expect(marked).toHaveLength(1);
    expect(marked[0]).toHaveTextContent(picked[0] ?? '');
  });

  it('shows a colour swatch for a label with a colour', async () => {
    const user = userEvent.setup();
    render(<Wrapt />);
    await user.click(input());
    const first = (await options())[0];
    const swatch = first?.querySelector('[data-slot="combobox-swatch"]');
    expect(swatch).not.toBeNull();
  });

  it('Backspace on an empty input removes the last chip', async () => {
    const user = userEvent.setup();
    const change = vi.fn();
    render(<Wrapt initial={['frontend', 'backend']} onChange={change} />);
    await user.click(input());
    await user.keyboard('{Backspace}');
    expect(change).toHaveBeenLastCalledWith(['frontend']);
  });

  it('offers Create tag only for an unknown name, and Enter adds it', async () => {
    const user = userEvent.setup();
    const change = vi.fn();
    render(<Wrapt onChange={change} />);
    await user.click(input());
    await user.type(input(), 'brand');
    expect(await screen.findByRole('option', { name: 'Create tag "brand"' })).toBeInTheDocument();
    await user.keyboard('{Enter}');
    expect(change).toHaveBeenLastCalledWith(['brand']);
    expect(screen.getByRole('button', { name: 'Remove brand' })).toBeInTheDocument();
  });

  it('never offers Create for a name that matches case-insensitively', async () => {
    const user = userEvent.setup();
    render(<Wrapt />);
    await user.click(input());
    await user.type(input(), 'customer');
    expect(await screen.findByRole('option', { name: 'Customer' })).toBeInTheDocument();
    expect(screen.queryByRole('option', { name: /Create tag/ })).toBeNull();
  });

  it('never offers Create when the member may not create tags', async () => {
    const user = userEvent.setup();
    render(<Wrapt canCreate={false} />);
    await user.click(input());
    await user.type(input(), 'brand');
    await waitFor(() => {
      expect(screen.queryByRole('option')).toBeNull();
    });
    expect(screen.getByText('No matches')).toBeInTheDocument();
  });

  it('Escape closes the list', async () => {
    const user = userEvent.setup();
    render(<Wrapt />);
    await user.click(input());
    await screen.findByRole('listbox');
    await user.keyboard('{Escape}');
    await waitFor(() => {
      expect(screen.queryByRole('listbox')).toBeNull();
    });
  });
});
