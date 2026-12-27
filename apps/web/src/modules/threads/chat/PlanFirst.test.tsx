import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { cleanup, render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { optionsQuery, threadQuery } from '../api';
import { GUEST_OUTDATED } from '../model-controls';
import { options } from '../new-thread/model-options.fixture';
import type { Thread } from '../types';
import { Composer } from './Composer';

const sendMessage = vi.fn();
let viewer = { id: 'owner-1', role: 'member' };

vi.mock('@/shell/sdk', async (importOriginal) => ({
  ...(await importOriginal<typeof import('@/shell/sdk')>()),
  useCurrentUser: () => viewer,
  usePluginEnabled: () => false,
  useShortcut: () => undefined,
  useRefPicker: () => ({ list: null, aria: {}, onKeyDown: () => false }),
}));
vi.mock('@tanstack/react-router', async (importOriginal) => ({
  ...(await importOriginal<typeof import('@tanstack/react-router')>()),
  useRouter: () => ({ history: { push: vi.fn() } }),
  useNavigate: () => vi.fn(),
}));
vi.mock('../requests', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../requests')>()),
  sendMessage: (...args: unknown[]) => sendMessage(...args) as unknown,
}));
vi.mock('./use-presence', () => ({ usePresence: () => vi.fn() }));

const thread = (extra: Record<string, unknown> = {}): Thread =>
  ({
    key: 'TH-1',
    version: 1,
    owner_id: 'owner-1',
    agent: 'claude',
    model: 'opus-5-5',
    fast: false,
    model_controls: true,
    plan_mode: true,
    autonomy: 'autonomous',
    kind: 'chat',
    status: 'idle',
    members: [],
    ...extra,
  }) as unknown as Thread;

function show(t: Thread) {
  const client = new QueryClient();
  client.setQueryData(optionsQuery().queryKey, options);
  client.setQueryData(threadQuery(t.key).queryKey, t);
  render(
    <QueryClientProvider client={client}>
      <Composer thread={t} />
    </QueryClientProvider>,
  );
}

const openMenu = async () => {
  await userEvent.click(screen.getByRole('button', { name: 'Add' }));
  return screen.getByRole('menuitem', { name: /Plan first/ });
};

beforeEach(() => {
  viewer = { id: 'owner-1', role: 'member' };
  sendMessage.mockReset().mockResolvedValue({ seq: 3, queued: false });
});
afterEach(cleanup);

describe('Plan first in the follow-up composer (TC5)', () => {
  it('turns the tag on, sends plan once and goes off again', async () => {
    show(thread());
    await userEvent.click(await openMenu());
    expect(screen.getByRole('button', { name: 'Turn off plan first' })).toBeInTheDocument();
    await userEvent.type(screen.getByRole('textbox', { name: /Message/ }), 'Plan the rework');
    await userEvent.click(screen.getByRole('button', { name: 'Send' }));
    await waitFor(() => {
      expect(sendMessage).toHaveBeenCalledTimes(1);
    });
    expect(sendMessage.mock.calls[0]?.[1]).toMatchObject({ text: 'Plan the rework', plan: true });
    await waitFor(() => {
      expect(screen.queryByRole('button', { name: 'Turn off plan first' })).toBeNull();
    });
    await userEvent.type(screen.getByRole('textbox', { name: /Message/ }), 'Go on');
    await userEvent.click(screen.getByRole('button', { name: 'Send' }));
    await waitFor(() => {
      expect(sendMessage).toHaveBeenCalledTimes(2);
    });
    expect(sendMessage.mock.calls[1]?.[1]).not.toHaveProperty('plan');
  });

  it('shows a check in the menu while on and the x on the tag turns it off', async () => {
    show(thread());
    await userEvent.click(await openMenu());
    await userEvent.click(screen.getByRole('button', { name: 'Add' }));
    expect(
      screen.getByRole('menuitem', { name: /Plan first/ }).querySelector('svg:last-child'),
    ).not.toBeNull();
    await userEvent.keyboard('{Escape}');
    await userEvent.click(screen.getByRole('button', { name: 'Turn off plan first' }));
    expect(screen.queryByRole('button', { name: 'Turn off plan first' })).toBeNull();
  });

  it('keeps it on when the post fails', async () => {
    sendMessage.mockRejectedValueOnce(new Error('boom'));
    show(thread());
    await userEvent.click(await openMenu());
    await userEvent.type(screen.getByRole('textbox', { name: /Message/ }), 'Plan it');
    await userEvent.click(screen.getByRole('button', { name: 'Send' }));
    await waitFor(() => {
      expect(sendMessage).toHaveBeenCalledTimes(1);
    });
    expect(screen.getByRole('button', { name: 'Turn off plan first' })).toBeInTheDocument();
  });

  it('is disabled on a machine image without plan mode, with the reason', async () => {
    show(thread({ plan_mode: false }));
    const item = await openMenu();
    expect(item).toBeDisabled();
    expect(item).toHaveTextContent(GUEST_OUTDATED.replace(/\.$/, ''));
  });

  it('is disabled with the model reason when the model has no plan mode', async () => {
    show(thread({ agent: 'codex', model: 'gpt-6' }));
    const item = await openMenu();
    expect(item).toBeDisabled();
    expect(item).toHaveTextContent('Not available for Codex');
  });

  it('is not offered to a viewer', () => {
    viewer = { id: 'someone', role: 'member' };
    show(thread());
    expect(screen.queryByRole('button', { name: 'Add' })).toBeNull();
  });
});
