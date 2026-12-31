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

  it('says that a plugin is not installed, and leads whoever can add one to Plugins', async () => {
    const onOpenPlugins = vi.fn();
    render(<NotAvailable moduleLabel="Tasks" installed={false} onOpenPlugins={onOpenPlugins} />);
    expect(screen.getByRole('heading', { name: 'Tasks is not installed' })).toBeInTheDocument();
    expect(screen.getByText(/You add plugins in Admin → Plugins\./)).toBeInTheDocument();
    await userEvent.click(screen.getByRole('button', { name: 'Open Plugins' }));
    expect(onOpenPlugins).toHaveBeenCalledOnce();
    expect(await runAxe(document.body)).toEqual([]);
  });

  it('tells everybody else whom to ask', () => {
    render(<NotAvailable moduleLabel="Tasks" installed={false} />);
    expect(screen.getByText(/Ask a workspace admin to add it\./)).toBeInTheDocument();
    expect(screen.queryByRole('button')).toBeNull();
  });
});
