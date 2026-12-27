import { render, screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { describe, expect, it, vi } from 'vitest';
import { runAxe } from '@/test/axe';
import { NotAvailable } from './NotAvailable';

describe('NotAvailable', () => {
  it('names the module and says it is switched off, without an id', async () => {
    render(<NotAvailable moduleLabel="Meetings" />);
    expect(screen.getByRole('heading', { name: 'Meetings is not available' })).toBeInTheDocument();
    expect(screen.getByText(/switched off for the workspace/)).toBeInTheDocument();
    expect(screen.queryByRole('button')).toBeNull();
    expect(await runAxe(document.body)).toEqual([]);
  });

  it('goes Home', async () => {
    const onGoHome = vi.fn();
    render(<NotAvailable moduleLabel="Meetings" onGoHome={onGoHome} />);
    await userEvent.click(screen.getByRole('button', { name: 'Go to Home' }));
    expect(onGoHome).toHaveBeenCalledOnce();
  });
});
