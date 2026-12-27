import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { cleanup, render, screen, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { emptyDraft, type DraftPatch, type NewThreadDraft } from './draft';
import { ModelChip } from './ModelChip';
import { options } from './model-options.fixture';
import { NewPermissionChip } from './NewPermissionChip';

function setup(patch: Partial<NewThreadDraft> = {}) {
  const change = vi.fn<(p: DraftPatch) => void>();
  const draft = { ...emptyDraft(), ...patch };
  render(
    <QueryClientProvider client={new QueryClient()}>
      <ModelChip draft={draft} change={change} options={options} project={undefined} />
    </QueryClientProvider>,
  );
  return change;
}

afterEach(cleanup);

describe('the new-thread model chip (TC4)', () => {
  it('shows the model label, the default effort and no bolt', () => {
    setup();
    const chip = screen.getByRole('button', { name: /Opus 5\.5/ });
    expect(chip).toHaveTextContent('Opus 5.5');
    expect(chip).toHaveTextContent('High');
    expect(within(chip).queryByTitle('Fast mode')).toBeNull();
  });

  it('shows the chosen effort and a bolt when fast is on', () => {
    setup({ effort: 'max', fast: true });
    const chip = screen.getByRole('button', { name: /Opus 5\.5/ });
    expect(chip).toHaveTextContent('Max');
    expect(within(chip).getByTitle('Fast mode')).toBeInTheDocument();
  });

  it('lists only the efforts of the model and marks the current one', async () => {
    setup({ model: 'sonnet-5-5' });
    await userEvent.click(screen.getByRole('button', { name: /Sonnet 5\.5/ }));
    const row = screen.getByRole('group', { name: 'Reasoning' });
    expect(
      within(row)
        .getAllByRole('button')
        .map((b) => b.textContent),
    ).toEqual(['Low', 'Medium', 'High']);
    expect(within(row).getByRole('button', { name: 'Medium' })).toHaveAttribute(
      'aria-pressed',
      'true',
    );
    expect(within(row).getByRole('button', { name: 'High' })).toHaveAttribute(
      'aria-pressed',
      'false',
    );
    expect(screen.queryByRole('switch', { name: 'Fast mode' })).toBeNull();
    expect(screen.queryByText(/Admins choose/)).toBeNull();
  });

  it('sets the effort and the fast switch only on a fast model', async () => {
    const change = setup();
    await userEvent.click(screen.getByRole('button', { name: /Opus 5\.5/ }));
    await userEvent.click(screen.getByRole('button', { name: 'Extra high' }));
    expect(change).toHaveBeenLastCalledWith(expect.objectContaining({ effort: 'xhigh' }));
    await userEvent.click(screen.getByRole('switch', { name: 'Fast mode' }));
    expect(change).toHaveBeenLastCalledWith(expect.objectContaining({ fast: true }));
  });

  it('a model without fast clears fast, and an effort it lacks', async () => {
    const change = setup({ effort: 'max', fast: true });
    await userEvent.click(screen.getByRole('button', { name: /Opus 5\.5/ }));
    await userEvent.click(screen.getByRole('option', { name: /Sonnet 5\.5/ }));
    expect(change).toHaveBeenCalledWith({
      agent: 'claude',
      model: 'sonnet-5-5',
      effort: undefined,
      fast: undefined,
    });
  });

  it('picking an effort on another agent tab sets that agent and its default model', async () => {
    const change = setup();
    await userEvent.click(screen.getByRole('button', { name: /Opus 5\.5/ }));
    await userEvent.click(screen.getByRole('tab', { name: 'Codex' }));
    await userEvent.click(screen.getByRole('button', { name: 'Low' }));
    expect(change).toHaveBeenCalledWith(
      expect.objectContaining({ agent: 'codex', model: 'gpt-6', effort: 'low' }),
    );
  });

  it('fast is disabled while Approve for me is chosen', async () => {
    setup({ autonomy: 'auto' });
    await userEvent.click(screen.getByRole('button', { name: /Opus 5\.5/ }));
    expect(screen.getByRole('switch', { name: 'Fast mode' })).toHaveAttribute(
      'aria-disabled',
      'true',
    );
  });
});

describe('the new-thread permission chip (TC4)', () => {
  const open = async (patch: Partial<NewThreadDraft>) => {
    const change = vi.fn<(p: DraftPatch) => void>();
    render(
      <NewPermissionChip
        draft={{ ...emptyDraft(), ...patch }}
        change={change}
        options={options}
        project={undefined}
      />,
    );
    await userEvent.click(screen.getByRole('button', { name: /Full access/ }));
    return change;
  };

  it('lists Full access, Approve for me, Ask first in that order with the hint', async () => {
    await open({});
    const labels = screen
      .getAllByRole('button')
      .map((b) => b.textContent)
      .filter((t) => /Full access|Approve for me|Ask first/.test(t));
    expect(labels[1]).toContain('Full access');
    expect(labels[2]).toContain('Approve for me');
    expect(labels[3]).toContain('Ask first');
    expect(
      screen.getByText('A safety check approves routine actions and asks you before risky ones.'),
    ).toBeInTheDocument();
  });

  it('is disabled for Codex, naming Claude Code', async () => {
    await open({ agent: 'codex', model: 'gpt-6' });
    const row = screen.getByRole('button', { name: /Approve for me/ });
    expect(row).toBeDisabled();
    expect(row).toHaveTextContent('Claude Code only');
  });

  it('is disabled with fast mode on', async () => {
    await open({ fast: true });
    const row = screen.getByRole('button', { name: /Approve for me/ });
    expect(row).toBeDisabled();
    expect(row).toHaveTextContent('Not with fast mode');
  });

  it('is chosen on a click when nothing excludes it', async () => {
    const change = await open({});
    await userEvent.click(screen.getByRole('button', { name: /Approve for me/ }));
    expect(change).toHaveBeenCalledWith({ autonomy: 'auto' });
  });
});

describe('agents the person cannot use (OS5b-1)', () => {
  type Agent = (typeof options.agents)[number];
  const NOT_CONNECTED = {
    code: 'not_connected',
    reason: 'Not connected',
    detail: 'Connect a Codex account in AI accounts.',
    href: '/admin/threads.pool',
  } as const;
  /** The options with `patch` applied to one agent. */
  const withAgent = (
    agent: string,
    patch: Record<string, unknown>,
    extra = {},
  ): typeof options => ({
    ...options,
    ...extra,
    agents: options.agents.map((a) => (a.agent === agent ? { ...a, ...patch } : a)),
  });
  const LOCAL = {
    name: 'managed-local',
    kind: 'host',
    state: 'online',
    running: 0,
    local: true,
    guest_capabilities: [],
  };
  const REMOTE = {
    name: 'lab',
    kind: 'docker',
    state: 'online',
    running: 0,
    guest_capabilities: [],
  };
  const show = (opts: typeof options, patch: Partial<NewThreadDraft> = {}) => {
    const change = vi.fn<(p: DraftPatch) => void>();
    render(
      <QueryClientProvider client={new QueryClient()}>
        <ModelChip
          draft={{ ...emptyDraft(), ...patch }}
          change={change}
          options={opts}
          project={undefined}
        />
      </QueryClientProvider>,
    );
    return change;
  };
  const openChip = async () => {
    await userEvent.click(screen.getByTitle('Agent, model and reasoning'));
    return within(screen.getByRole('dialog', { name: 'Agent, model and reasoning' }));
  };

  it("keeps the tab clickable and says why, the reason a link to where it's fixed", async () => {
    show(withAgent('codex', { unavailable: NOT_CONNECTED, disabled_reason: NOT_CONNECTED.detail }));
    const pop = await openChip();
    const codex = pop.getByRole('tab', { name: 'Codex' });
    expect(codex).toBeEnabled();
    await userEvent.click(codex);
    expect(pop.getByText('Could not load models for Codex.')).toBeVisible();
    expect(pop.getByRole('link', { name: 'Not connected' })).toHaveAttribute(
      'href',
      '/admin/threads.pool',
    );
    expect(pop.getByText('Connect a Codex account in AI accounts.')).toBeVisible();
    expect(pop.queryByRole('listbox', { name: 'Model' })).toBeNull();
    expect(pop.queryByRole('textbox', { name: 'Search models' })).toBeNull();
  });

  it('shows the reason as text when there is nowhere to fix it', async () => {
    show(withAgent('codex', { unavailable: { ...NOT_CONNECTED, href: null } }));
    const pop = await openChip();
    await userEvent.click(pop.getByRole('tab', { name: 'Codex' }));
    expect(pop.getByText('Not connected')).toBeVisible();
    expect(pop.queryByRole('link')).toBeNull();
  });

  it("reads Select model, with no mark and no effort, when the draft's agent cannot be used", () => {
    show(withAgent('codex', { unavailable: NOT_CONNECTED }), { agent: 'codex' });
    const chip = screen.getByTitle('Agent, model and reasoning');
    expect(chip).toHaveTextContent(/^Select model$/);
    expect(within(chip).queryByRole('img')).toBeNull();
  });

  it('disables a model the viewer cannot start, with the reason in faint text', async () => {
    const claude = options.agents[0] as Agent;
    show(
      withAgent('claude', {
        model_options: claude.model_options?.map((m) =>
          m.id === 'sonnet-5-5'
            ? { ...m, unavailable_reason: 'No Anthropic API key is connected.' }
            : m,
        ),
      }),
    );
    const pop = await openChip();
    const sonnet = pop.getByRole('option', { name: /Sonnet 5\.5/ });
    expect(sonnet).toBeDisabled();
    expect(sonnet).toHaveTextContent('No Anthropic API key is connected.');
    expect(pop.getByRole('option', { name: /Opus 5\.5/ })).toBeEnabled();
  });

  it("lists this computer's own models on the host runner, and the image's elsewhere (M3)", async () => {
    const host = {
      default_model: 'haiku-5-5',
      models: ['haiku-5-5'],
      model_options: [
        {
          id: 'haiku-5-5',
          label: 'Haiku 5.5',
          efforts: ['low', 'medium'],
          default_effort: null,
          fast: false,
          plan_mode: true,
        },
      ],
      models_listed_at: '2026-12-10T09:00:00Z',
    };
    const opts = withAgent('claude', { host }, { runners: [REMOTE, LOCAL] });
    show(opts, { runner: 'managed-local' });
    expect(screen.getByTitle('Agent, model and reasoning')).toHaveTextContent('Haiku 5.5');
    const pop = await openChip();
    expect(pop.getAllByRole('option').map((o) => o.textContent)).toEqual(['Haiku 5.5Default']);
    cleanup();
    show(opts, { runner: 'lab' });
    expect(screen.getByTitle('Agent, model and reasoning')).toHaveTextContent('Opus 5.5');
  });

  it("moves the default agent on the host runner when this computer lacks the agent's CLI (M3)", async () => {
    const host = {
      unavailable: {
        code: 'cli_not_found',
        reason: 'CLI not found',
        detail: 'Claude Code is not installed on this computer.',
      },
      default_model: '',
      models: [],
      model_options: [],
    };
    const opts = withAgent('claude', { host }, { runners: [REMOTE, LOCAL] });
    show(opts, { runner: 'managed-local' });
    expect(screen.getByTitle('Agent, model and reasoning')).toHaveTextContent('GPT-6');
    const pop = await openChip();
    expect(pop.getByRole('tab', { name: 'Codex' })).toHaveTextContent('Default');
    await userEvent.click(pop.getByRole('tab', { name: 'Claude Code' }));
    expect(pop.getByText('Could not load models for Claude Code.')).toBeVisible();
    expect(pop.getByText('CLI not found')).toBeVisible();
    cleanup();
    // On a remote runner the host's CLI does not matter.
    show(opts, { runner: 'lab' });
    expect(screen.getByTitle('Agent, model and reasoning')).toHaveTextContent('Opus 5.5');
  });
});
