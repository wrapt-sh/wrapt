import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { render, screen } from '@testing-library/react';
import { describe, expect, it, vi } from 'vitest';
import type { Thread, ThreadOptions } from '../types';
import { AgentSection } from './AgentSection';

let options: ThreadOptions | undefined;
vi.mock('../api', () => ({
  optionsQuery: () => ({ queryKey: ['options'], queryFn: () => Promise.resolve(options) }),
}));

const OPTIONS = {
  agents: [
    {
      agent: 'claude',
      label: 'Claude Code',
      model_options: [
        {
          id: 'claude-opus-5-5',
          label: 'Opus 5.5',
          efforts: ['low', 'medium', 'high', 'xhigh', 'max'],
          default_effort: 'medium',
          fast: true,
          plan_mode: false,
          context_window: 1_000_000,
        },
      ],
    },
  ],
} as unknown as ThreadOptions;

function thread(extra: Record<string, unknown> = {}): Thread {
  return {
    key: 'TH-1',
    agent: 'claude',
    model: 'claude-opus-5-5',
    effort: 'high',
    fast: true,
    autonomy: 'autonomous',
    ...extra,
  } as unknown as Thread;
}

function show(t: Thread, loaded: ThreadOptions | undefined = OPTIONS) {
  options = loaded;
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  return render(
    <QueryClientProvider client={client}>
      <AgentSection thread={t} />
    </QueryClientProvider>,
  );
}

describe('AgentSection', () => {
  it('shows the agent, the model with effort and fast, and the permissions', async () => {
    show(thread());
    expect(await screen.findByText('Opus 5.5 · High · Fast')).toBeVisible();
    expect(screen.getByText('Claude Code')).toBeVisible();
    expect(screen.getByText('Full access')).toBeVisible();
    expect(screen.getByRole('heading', { name: 'Agent' })).toBeVisible();
  });

  it('shows the model default effort when the thread has none', async () => {
    show(thread({ effort: null, fast: false }));
    expect(await screen.findByText('Opus 5.5 · Medium')).toBeVisible();
  });

  it('names Approve for me and Ask first', async () => {
    const { unmount } = show(thread({ autonomy: 'auto' }));
    expect(await screen.findByText('Approve for me')).toBeVisible();
    unmount();
    show(thread({ autonomy: 'ask' }));
    expect(await screen.findByText('Ask first')).toBeVisible();
  });

  it('falls back to the ids when the options do not list the model', async () => {
    show(thread({ model: 'claude-future-9', effort: null, fast: false }));
    expect(await screen.findByText('claude-future-9')).toBeVisible();
  });
});
