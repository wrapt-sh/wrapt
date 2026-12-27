import { render, screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { useState } from 'react';
import { describe, expect, it, vi } from 'vitest';
import { runAxe } from '@/test/axe';
import { RecipientField } from './RecipientField';
import type { Recipient } from './types';

const JONAS: Recipient = { name: 'Jonas Weber', email: 'jonas@kestrel-robotics.example' };

function Wrapt({
  initial = [],
  onProblem,
}: {
  initial?: Recipient[];
  onProblem: (m: string) => void;
}) {
  const [recipients, setRecipients] = useState<Recipient[]>(initial);
  const [query, setQuery] = useState('');
  return (
    <>
      <label htmlFor="to">To</label>
      <RecipientField
        id="to"
        recipients={recipients}
        onChange={setRecipients}
        query={query}
        onQueryChange={setQuery}
        onProblem={onProblem}
      />
    </>
  );
}

describe('RecipientField', () => {
  it('shows a chip with the name and the address, and removes it', async () => {
    const user = userEvent.setup();
    render(<Wrapt initial={[JONAS]} onProblem={vi.fn()} />);
    expect(screen.getByText('Jonas Weber')).toBeVisible();
    expect(screen.getByText(JONAS.email)).toBeVisible();
    await user.click(screen.getByRole('button', { name: 'Remove Jonas Weber' }));
    expect(screen.queryByText('Jonas Weber')).toBeNull();
  });

  it('adds on Enter and on comma, naming the chip after the part before the @', async () => {
    const user = userEvent.setup();
    render(<Wrapt onProblem={vi.fn()} />);
    await user.type(screen.getByLabelText('To'), 'lea@tessellate.example{Enter}');
    await user.type(screen.getByLabelText('To'), 'sam@driftwood.example,');
    expect(screen.getByText('lea')).toBeVisible();
    expect(screen.getByText('sam')).toBeVisible();
    expect(screen.getByLabelText('To')).toHaveValue('');
  });

  it('keeps an invalid address in the box and reports it', async () => {
    const user = userEvent.setup();
    const onProblem = vi.fn();
    render(<Wrapt onProblem={onProblem} />);
    await user.type(screen.getByLabelText('To'), 'nope{Enter}');
    expect(onProblem).toHaveBeenLastCalledWith('nope is not a valid email address.');
    expect(screen.getByLabelText('To')).toHaveValue('nope');
  });

  it('does not add the same address twice', async () => {
    const user = userEvent.setup();
    render(<Wrapt initial={[JONAS]} onProblem={vi.fn()} />);
    await user.type(screen.getByLabelText('To'), 'JONAS@kestrel-robotics.example{Enter}');
    expect(screen.getAllByRole('button', { name: /^Remove/ })).toHaveLength(1);
  });

  it('removes the last chip on Backspace in an empty box', async () => {
    const user = userEvent.setup();
    render(<Wrapt initial={[JONAS]} onProblem={vi.fn()} />);
    await user.click(screen.getByLabelText('To'));
    await user.keyboard('{Backspace}');
    expect(screen.queryByText('Jonas Weber')).toBeNull();
  });

  it('has no axe violations', async () => {
    const { container } = render(<Wrapt initial={[JONAS]} onProblem={vi.fn()} />);
    expect(await runAxe(container)).toEqual([]);
  });
});
