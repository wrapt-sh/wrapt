import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { cleanup, render, screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { optionsQuery } from '../api';
import { GUEST_OUTDATED } from '../model-controls';
import { options } from '../new-thread/model-options.fixture';
import type { Thread } from '../types';
import { PermissionChip } from './PermissionChip';

const setAutonomy = vi.fn();

vi.mock('@/shell/sdk', async (importOriginal) => ({
  ...(await importOriginal<typeof import('@/shell/sdk')>()),
  useCurrentUser: () => ({ id: 'owner-1', role: 'member' }),
}));
vi.mock('../hooks/use-thread-actions', () => ({ useThreadActions: () => ({ setAutonomy }) }));

const thread = (extra: Record<string, unknown> = {}): Thread =>
  ({
    key: 'TH-1',
    version: 1,
    owner_id: 'owner-1',
    agent: 'claude',
    model: 'opus-5-5',
    fast: false,
    model_controls: true,
    autonomy: 'autonomous',
    kind: 'chat',
    ...extra,
  }) as unknown as Thread;

async function open(t: Thread) {
  const client = new QueryClient();
  client.setQueryData(optionsQuery().queryKey, options);
  render(
    <QueryClientProvider client={client}>
      <PermissionChip thread={t} />
    </QueryClientProvider>,
  );
  await userEvent.click(screen.getByRole('button', { name: /Full access/ }));
}

beforeEach(() => {
  setAutonomy.mockReset();
});
afterEach(cleanup);

describe('the running thread permission chip (TC4)', () => {
  it('offers Approve for me and sets it', async () => {
    await open(thread());
    await userEvent.click(screen.getByRole('button', { name: /Approve for me/ }));
    expect(setAutonomy).toHaveBeenCalledWith('auto');
  });

  it('disables Approve for me for Codex and with fast mode on', async () => {
    await open(thread({ agent: 'codex', model: 'gpt-6' }));
    expect(screen.getByRole('button', { name: /Approve for me/ })).toBeDisabled();
    cleanup();
    await open(thread({ fast: true }));
    const row = screen.getByRole('button', { name: /Approve for me/ });
    expect(row).toBeDisabled();
    expect(row).toHaveTextContent('Not with fast mode');
  });

  it('disables only Approve for me on an outdated machine image, with the reason', async () => {
    await open(thread({ model_controls: false }));
    const row = screen.getByRole('button', { name: /Approve for me/ });
    expect(row).toBeDisabled();
    expect(row).toHaveTextContent(GUEST_OUTDATED);
    expect(screen.getByRole('button', { name: /Ask first/ })).toBeEnabled();
  });
});
