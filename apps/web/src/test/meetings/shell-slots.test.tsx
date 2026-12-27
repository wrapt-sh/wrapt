import { screen, within } from '@testing-library/react';
import { describe, expect, it } from 'vitest';
import { open, setupMeetingsWorld } from './harness';

setupMeetingsWorld();

describe('meetings in the shell slots (CC2b G8.1)', () => {
  it('a meeting ref peeks with its facts', async () => {
    const { router } = await open('/meetings/M-41?peek=M-40');
    expect(router.state.location.pathname).toBe('/meetings/M-41');
    expect(await screen.findByRole('group', { name: 'Meeting summary' })).toHaveTextContent(
      'Northwind: pilot week 3 check-in',
    );
  });

  it('a ref with a time peeks with an Open at link to that moment', async () => {
    await open('/meetings/M-41?peek=M-40@01:40');
    const peek = await screen.findByRole('group', { name: 'Meeting summary' });
    const link = within(peek).getByRole('link', { name: 'Open at 01:40' });
    expect(link).toHaveAttribute('href', expect.stringContaining('/meetings/M-40?t=100'));
  });
});
