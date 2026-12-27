import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { cleanup, render, screen, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { optionsQuery } from '../api';
import { GUEST_OUTDATED } from '../model-controls';
import { options } from '../new-thread/model-options.fixture';
import type { Thread } from '../types';
import { FollowModelChip } from './FollowModelChip';

const setModel = vi.fn();
const setAutonomy = vi.fn();
let viewer = { id: 'owner-1', role: 'member' };

vi.mock('@/shell/sdk', async (importOriginal) => ({
  ...(await importOriginal<typeof import('@/shell/sdk')>()),
  useCurrentUser: () => viewer,
}));
vi.mock('../hooks/use-thread-actions', () => ({
  useThreadActions: () => ({ setModel, setAutonomy }),
}));

const thread = (extra: Record<string, unknown> = {}): Thread =>
  ({
    key: 'TH-1',
    version: 1,
    owner_id: 'owner-1',
    agent: 'claude',
    model: 'opus-5-5',
    effort: null,
    fast: false,
    model_controls: true,
    autonomy: 'autonomous',
    kind: 'chat',
    ...extra,
  }) as unknown as Thread;

/** The options with OpenCode: models of two vendors, run on each vendor's API key (OS5c-1). */
const withOpencode = {
  ...options,
  agents: [
    ...options.agents,
    {
      agent: 'opencode',
      label: 'OpenCode',
      models: ['anthropic/opus-5-5', 'anthropic/sonnet-5-5', 'openai/gpt-6'],
      model_options: [
        { id: 'anthropic/opus-5-5', label: 'Opus 5.5', efforts: ['low', 'medium', 'high'] },
        { id: 'anthropic/sonnet-5-5', label: 'Sonnet 5.5', efforts: ['low', 'medium', 'high'] },
        { id: 'openai/gpt-6', label: 'GPT-6', efforts: ['low', 'medium', 'high'] },
      ].map((m) => ({ ...m, default_effort: null, fast: false, plan_mode: false })),
      default_model: 'anthropic/opus-5-5',
      autonomy: ['autonomous'],
      disabled_reason: null,
    },
  ],
} as unknown as typeof options;

function show(node: React.ReactNode, data: typeof options = options) {
  const client = new QueryClient();
  client.setQueryData(optionsQuery().queryKey, data);
  render(<QueryClientProvider client={client}>{node}</QueryClientProvider>);
}

beforeEach(() => {
  viewer = { id: 'owner-1', role: 'member' };
  setModel.mockReset();
  setAutonomy.mockReset();
});
afterEach(cleanup);

describe('the running thread model chip (TC4)', () => {
  it('shows the label, the effort and a bolt when fast', () => {
    show(<FollowModelChip thread={thread({ effort: 'max', fast: true })} />);
    const chip = screen.getByRole('button', { name: /Opus 5\.5/ });
    expect(chip).toHaveTextContent('Max');
    expect(chip.querySelector('[title="Fast mode"]')).not.toBeNull();
  });

  it('disables the other agents and says a new model applies from the next message', async () => {
    show(<FollowModelChip thread={thread()} />);
    await userEvent.click(screen.getByRole('button', { name: /Opus 5\.5/ }));
    const other = screen.getByRole('tab', { name: 'Codex' });
    expect(other).toBeDisabled();
    expect(other).toHaveAttribute('title', 'The agent is fixed once a thread starts');
    expect(screen.getByText('A new model applies from the next message.')).toBeInTheDocument();
  });

  it("keeps a started OpenCode thread on its vendor's models and says so (D3b)", async () => {
    show(
      <FollowModelChip thread={thread({ agent: 'opencode', model: 'anthropic/opus-5-5' })} />,
      withOpencode,
    );
    await userEvent.click(screen.getByRole('button', { name: /Opus 5\.5/ }));
    const models = screen.getAllByRole('option').map((o) => o.textContent);
    expect(models.some((m) => m.includes('Sonnet 5.5'))).toBe(true);
    expect(models.some((m) => m.includes('GPT-6'))).toBe(false);
    expect(
      screen.getByText(
        'A new model applies from the next message. OpenCode keeps Anthropic models in this thread; start a new thread for another vendor.',
      ),
    ).toBeInTheDocument();
    await userEvent.click(screen.getByRole('option', { name: /Sonnet 5\.5/ }));
    expect(setModel).toHaveBeenLastCalledWith({ model: 'anthropic/sonnet-5-5' });
  });

  it('PATCHes the model, the effort and fast mode', async () => {
    show(<FollowModelChip thread={thread()} />);
    await userEvent.click(screen.getByRole('button', { name: /Opus 5\.5/ }));
    await userEvent.click(screen.getByRole('button', { name: 'Max' }));
    expect(setModel).toHaveBeenLastCalledWith({ effort: 'max' });
    await userEvent.click(screen.getByRole('switch', { name: 'Fast mode' }));
    expect(setModel).toHaveBeenLastCalledWith({ fast: true });
    await userEvent.click(screen.getByRole('option', { name: /Sonnet 5\.5/ }));
    expect(setModel).toHaveBeenLastCalledWith({ model: 'sonnet-5-5' });
  });

  it('sends the effort back to the default when the new model does not offer the current one', async () => {
    const noEfforts = {
      ...withOpencode,
      agents: withOpencode.agents.map((a) =>
        a.agent !== 'opencode'
          ? a
          : {
              ...a,
              models: [...a.models, 'openai/chat-latest'],
              model_options: [
                ...(a.model_options ?? []),
                {
                  id: 'openai/chat-latest',
                  label: 'Chat Latest',
                  efforts: [],
                  default_effort: null,
                  fast: false,
                  plan_mode: false,
                },
              ],
            },
      ),
    };
    show(
      <FollowModelChip
        thread={thread({ agent: 'opencode', model: 'openai/gpt-6', effort: 'high' })}
      />,
      noEfforts,
    );
    await userEvent.click(screen.getByRole('button', { name: /GPT-6/ }));
    await userEvent.click(screen.getByRole('option', { name: /Chat Latest/ }));
    expect(setModel).toHaveBeenLastCalledWith({ model: 'openai/chat-latest', effort: null });
    // A model that offers the current effort keeps it.
    setModel.mockReset();
    cleanup();
    show(
      <FollowModelChip
        thread={thread({ agent: 'opencode', model: 'anthropic/opus-5-5', effort: 'high' })}
      />,
      noEfforts,
    );
    await userEvent.click(screen.getByRole('button', { name: /Opus 5\.5/ }));
    await userEvent.click(screen.getByRole('option', { name: /Sonnet 5\.5/ }));
    expect(setModel).toHaveBeenLastCalledWith({ model: 'anthropic/sonnet-5-5' });
  });

  it('is only a label for people who cannot manage the thread and on loop runs', () => {
    viewer = { id: 'someone', role: 'member' };
    show(<FollowModelChip thread={thread()} />);
    expect(screen.queryByRole('button')).toBeNull();
    expect(screen.getByText('Opus 5.5')).toBeInTheDocument();
    cleanup();
    viewer = { id: 'owner-1', role: 'member' };
    show(<FollowModelChip thread={thread({ kind: 'loop_run' })} />);
    expect(screen.queryByRole('button')).toBeNull();
  });

  it('is only a label on a failed thread, whose model the server no longer changes', () => {
    show(<FollowModelChip thread={thread({ status: 'failed' })} />);
    expect(screen.queryByRole('button')).toBeNull();
    expect(screen.getByText('Opus 5.5')).toBeInTheDocument();
  });

  it('disables the controls and says why on an outdated machine image', async () => {
    show(<FollowModelChip thread={thread({ model_controls: false })} />);
    await userEvent.click(screen.getByRole('button', { name: /Opus 5\.5/ }));
    expect(screen.getByText(GUEST_OUTDATED)).toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Max' })).toBeDisabled();
    expect(screen.getByRole('option', { name: /Sonnet 5\.5/ })).toBeDisabled();
    expect(screen.getByRole('switch', { name: 'Fast mode' })).toHaveAttribute(
      'aria-disabled',
      'true',
    );
  });
});

describe("a started thread's chip ignores what the viewer could start (OS5b-1)", () => {
  const NOT_CONNECTED = {
    code: 'not_connected',
    reason: 'Not connected',
    detail: 'Ask an administrator to connect a Claude account.',
  };
  /** The options with `patch` applied to one agent. */
  const withAgent = (
    base: typeof options,
    agent: string,
    patch: Record<string, unknown>,
  ): typeof options => ({
    ...base,
    agents: base.agents.map((a) => (a.agent === agent ? { ...a, ...patch } : a)),
  });

  it('keeps the agent and its models although the viewer cannot start it', async () => {
    const claude = options.agents[0];
    const data = withAgent(options, 'claude', {
      unavailable: NOT_CONNECTED,
      disabled_reason: NOT_CONNECTED.detail,
      host: {
        unavailable: { code: 'cli_not_found', reason: 'CLI not found', detail: 'Not installed.' },
        default_model: '',
        models: [],
        model_options: [],
      },
      model_options: claude?.model_options?.map((m) => ({
        ...m,
        unavailable_reason: 'No Anthropic API key is connected.',
      })),
    });
    show(<FollowModelChip thread={thread()} />, data);
    await userEvent.click(screen.getByRole('button', { name: /Opus 5\.5/ }));
    expect(screen.queryByText(/Could not load models/)).toBeNull();
    expect(screen.getByRole('option', { name: /Sonnet 5\.5/ })).toBeEnabled();
    expect(screen.queryByText('No Anthropic API key is connected.')).toBeNull();
    await userEvent.click(screen.getByRole('option', { name: /Sonnet 5\.5/ }));
    expect(setModel).toHaveBeenLastCalledWith({ model: 'sonnet-5-5' });
  });

  it("lists this computer's models for a thread on the host runner", async () => {
    const data = withAgent(options, 'claude', {
      host: {
        default_model: 'haiku-5-5',
        models: ['opus-5-5', 'haiku-5-5'],
        model_options: [
          {
            id: 'opus-5-5',
            label: 'Opus 5.5',
            efforts: ['low'],
            default_effort: null,
            fast: false,
            plan_mode: true,
          },
          {
            id: 'haiku-5-5',
            label: 'Haiku 5.5',
            efforts: ['low'],
            default_effort: null,
            fast: false,
            plan_mode: true,
          },
        ],
      },
    });
    show(<FollowModelChip thread={thread({ runner: { kind: 'host', egress: 'open' } })} />, data);
    await userEvent.click(screen.getByRole('button', { name: /Opus 5\.5/ }));
    expect(screen.getAllByRole('option').map((o) => o.textContent)).toEqual([
      'Opus 5.5',
      'Haiku 5.5Default',
    ]);
    cleanup();
    show(<FollowModelChip thread={thread({ runner: { kind: 'docker', egress: 'open' } })} />, data);
    await userEvent.click(screen.getByRole('button', { name: /Opus 5\.5/ }));
    expect(screen.getAllByRole('option').map((o) => o.textContent)).toEqual([
      'Opus 5.5Default',
      'Sonnet 5.5',
    ]);
  });

  it('shows a model the agent no longer lists, which may go back to its default effort', async () => {
    show(<FollowModelChip thread={thread({ model: 'opus-4-8', effort: 'high', fast: true })} />);
    const chip = screen.getByRole('button', { name: /opus-4-8/ });
    expect(chip).toHaveTextContent('opus-4-8');
    expect(chip).toHaveTextContent('No longer listed');
    await userEvent.click(chip);
    const current = screen.getByRole('option', { name: /opus-4-8/ });
    expect(current).toHaveAttribute('aria-selected', 'true');
    expect(current).toHaveTextContent('No longer listed');
    const reasoning = within(screen.getByRole('group', { name: 'Reasoning' }));
    expect(reasoning.getByRole('button', { name: 'High' })).toBeDisabled();
    await userEvent.click(reasoning.getByRole('button', { name: 'Default' }));
    expect(setModel).toHaveBeenLastCalledWith({ effort: null });
    await userEvent.click(screen.getByRole('switch', { name: 'Fast mode' }));
    expect(setModel).toHaveBeenLastCalledWith({ fast: false });
    // A listed model can still be picked.
    await userEvent.click(screen.getByRole('option', { name: /Sonnet 5\.5/ }));
    expect(setModel).toHaveBeenLastCalledWith({ model: 'sonnet-5-5' });
  });
});
