import { render, screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { describe, expect, it, vi } from 'vitest';
import { createUnavailableApi } from '@/data/api';
import { EmptyState, ErrorState, LoadingState } from './States';
import { writeErrorMessage } from './write-error';
import { renderShell } from './test-harness';
import { ApiError } from '@wrapt/api-client/query';

describe('Loading, Empty and Error states', () => {
  it('say what is happening and offer Retry', async () => {
    const retry = vi.fn();
    const user = userEvent.setup();
    render(
      <>
        <LoadingState label="Loading sessions" />
        <EmptyState title="No sessions">Nothing yet.</EmptyState>
        <ErrorState title="Couldn't load" onRetry={retry} />
      </>,
    );
    expect(screen.getByRole('status')).toHaveTextContent('Loading sessions…');
    expect(screen.getByText('No sessions')).toBeVisible();
    expect(screen.getByText('Nothing yet.')).toBeVisible();
    expect(screen.getByRole('alert')).toHaveTextContent("Couldn't load");
    await user.click(screen.getByRole('button', { name: 'Retry' }));
    expect(retry).toHaveBeenCalledTimes(1);
  });

  it('an error without onRetry has no button', () => {
    render(<ErrorState />);
    expect(screen.queryByRole('button')).toBeNull();
  });
});

describe('NotFound and NoAccess states', () => {
  it('offer a way home inside the layout', async () => {
    const api = createUnavailableApi();
    const denied = await renderShell('/admin', { role: 'guest', api });
    expect(await screen.findByRole('heading', { name: 'Admin is for admins' })).toBeVisible();
    expect(screen.getByRole('link', { name: 'Go to Home' })).toHaveAttribute('href', '/');
    denied.unmount();
    await renderShell('/settings/nothing-here', { role: 'member', api });
    expect(await screen.findByRole('heading', { name: 'Section not found' })).toBeVisible();
    expect(screen.getByRole('link', { name: 'Go to Home' })).toHaveAttribute('href', '/');
  });
});

describe('writeErrorMessage', () => {
  it('names offline and maintenance, and falls back to a generic line', () => {
    expect(writeErrorMessage(ApiError.offline(), 'revoke it')).toMatch(/^Offline/);
    expect(writeErrorMessage(ApiError.maintenance(), 'revoke it')).toMatch(
      /^Read-only maintenance/,
    );
    expect(writeErrorMessage(new Error('x'), 'revoke it')).toBe("Couldn't revoke it. Try again.");
    expect(writeErrorMessage(new ApiError({ kind: 'forbidden', status: 403 }), 'revoke it')).toBe(
      "You can't revoke it.",
    );
  });
});
