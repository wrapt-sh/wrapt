import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { cleanup, render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { Thread } from '../types';
import { UserMessage } from './MessageRows';
import type { UserRow } from './timeline';

const resendMessage = vi.fn();
const reportFailure = vi.fn();

vi.mock('@/shell/sdk', async (importOriginal) => ({
  ...(await importOriginal<typeof import('@/shell/sdk')>()),
  PersonAvatar: () => null,
  PersonName: ({ userId }: { userId: string }) => <span>{`Person ${userId}`}</span>,
  useWriteState: () => ({ disabled: false }),
  guardedMutationFn: <A extends unknown[], R>(fn: (...args: A) => R) => fn,
}));
vi.mock('../requests', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../requests')>()),
  resendMessage: (...args: unknown[]) => resendMessage(...args) as unknown,
}));
vi.mock('../hooks/use-thread-actions', () => ({
  reportFailure: (...args: unknown[]) => {
    reportFailure(...args);
  },
}));

const row = (extra: Partial<UserRow> = {}): UserRow => ({
  id: '7',
  seq: 7,
  at: '2026-10-25T10:00:00.000Z',
  origin: 'chat',
  inConsole: false,
  kind: 'user',
  text: 'Push the branch',
  by: 'u1',
  attachments: [],
  queued: false,
  waitingForConsole: false,
  ...extra,
});

function show(r: UserRow, status: Thread['status'] = 'suspended', canTalk = true) {
  render(
    <QueryClientProvider client={new QueryClient()}>
      <UserMessage row={r} thread={{ key: 'TH-1', status }} canTalk={canTalk} />
    </QueryClientProvider>,
  );
}

const SAYS = 'This message may not have reached the agent.';
const button = () => screen.queryByRole('button', { name: 'Send again' });

beforeEach(() => {
  resendMessage.mockReset().mockResolvedValue({ seq: 9, queued: false });
  reportFailure.mockReset();
});
afterEach(cleanup);

describe('a message that may not have reached the agent', () => {
  it('says nothing about any other message', () => {
    show(row());
    expect(screen.queryByText(SAYS)).not.toBeInTheDocument();
    expect(button()).not.toBeInTheDocument();
  });

  it('says so and sends it again once', async () => {
    show(row({ undelivered: 'open' }));
    expect(screen.getByText(SAYS)).toBeInTheDocument();
    await userEvent.click(screen.getByRole('button', { name: 'Send again' }));
    await waitFor(() => {
      expect(resendMessage).toHaveBeenCalledWith('TH-1', 7, expect.any(String));
    });
    expect(await screen.findByText('Sent again.')).toBeInTheDocument();
    expect(button()).not.toBeInTheDocument();
  });

  it('offers nothing once somebody sent it again', () => {
    show(row({ undelivered: 'resent' }));
    expect(screen.getByText(SAYS)).toBeInTheDocument();
    expect(screen.getByText('Sent again.')).toBeInTheDocument();
    expect(button()).not.toBeInTheDocument();
  });

  it('says it to a viewer and on an ended thread without the offer', () => {
    show(row({ undelivered: 'open' }), 'idle', false);
    expect(screen.getByText(SAYS)).toBeInTheDocument();
    expect(button()).not.toBeInTheDocument();
    cleanup();
    show(row({ undelivered: 'open' }), 'done');
    expect(screen.getByText(SAYS)).toBeInTheDocument();
    expect(button()).not.toBeInTheDocument();
  });

  it('keeps the offer when sending failed', async () => {
    resendMessage.mockRejectedValue(new Error('offline'));
    show(row({ undelivered: 'open' }));
    await userEvent.click(screen.getByRole('button', { name: 'Send again' }));
    await waitFor(() => {
      expect(reportFailure).toHaveBeenCalledWith(
        'Could not send the message again',
        expect.any(Error),
      );
    });
    expect(button()).toBeEnabled();
  });
});
