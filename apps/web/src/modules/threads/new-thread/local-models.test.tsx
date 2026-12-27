import { QueryClient, QueryClientProvider, useQuery } from '@tanstack/react-query';
import { act, cleanup, render, screen, within } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { optionsQuery } from '../api';
import { agentUnavailable, defaultAgentFor } from '../model-controls';
import type { ModelOption, ThreadOptions } from '../types';
import { emptyDraft, type NewThreadDraft } from './draft';
import { ModelChip } from './ModelChip';
import { options as base } from './model-options.fixture';

/*
 * OpenCode's models on this computer (OS5d-1): the list is checked when the menu opens or OpenCode
 * is the draft's agent (D2), and what the person can use depends on the place (D6).
 */

type Check = 'running' | 'done' | 'failed';
const NO_KEY = 'No Anthropic API key is connected.';
const model = (id: string, unavailable_reason: string | null = null): ModelOption => ({
  id,
  label: id.slice(id.indexOf('/') + 1),
  efforts: [],
  default_effort: null,
  fast: false,
  plan_mode: false,
  unavailable_reason,
});
const OPUS = model('anthropic/claude-opus-5-5', NO_KEY);
const QWEN = model('ollama/qwen3.8:27b');
const NOT_CONNECTED = {
  code: 'not_connected',
  reason: 'Not connected',
  detail: 'Connect an Anthropic or OpenAI API key in AI accounts.',
};

/** No account at all: OpenCode runs only on this computer, and only while it has a local model. */
function optionsWith(check: Check, models: ModelOption[], runner = 'this-computer'): ThreadOptions {
  const usable = models.find((m) => m.unavailable_reason == null);
  return {
    ...base,
    agents: [
      ...base.agents.map((a) => ({ ...a, unavailable: NOT_CONNECTED })),
      {
        agent: 'opencode',
        label: 'OpenCode',
        default_model: OPUS.id,
        models: [OPUS.id],
        model_options: [OPUS],
        autonomy: ['autonomous'],
        disabled_reason: NOT_CONNECTED.detail,
        unavailable: NOT_CONNECTED,
        host: {
          unavailable: usable ? null : NOT_CONNECTED,
          check,
          default_model: (usable ?? OPUS).id,
          models: models.map((m) => m.id),
          model_options: models,
        },
      },
    ],
    runners: [
      { name: 'this-computer', kind: 'host', local: true, state: 'online' },
      { name: 'lab-docker', kind: 'docker', state: 'online' },
    ],
    default_runner: {
      name: runner,
      kind: runner === 'this-computer' ? 'host' : 'docker',
      allowed: true,
      state: 'online',
    },
  } as unknown as ThreadOptions;
}

let answers: (ThreadOptions | 'unreadable')[] = [];
let asked: string[] = [];
// Answered at once: the faked clock would run ahead of a mock server's answers.
vi.mock('@/shell/sdk', async (original) => ({
  ...(await original<typeof import('@/shell/sdk')>()),
  moduleRequest: (_method: string, path: string, o?: { query?: { check?: string } }) => {
    if (path !== '/api/v1/threads/options') throw new Error(`Not expected: ${path}`);
    asked.push(o?.query?.check ?? '-');
    const next = answers.length > 1 ? answers.shift() : answers[0];
    return Promise.resolve(
      next === 'unreadable'
        ? { error: {}, response: new Response(null, { status: 502 }) }
        : { data: next, response: new Response(null, { status: 200 }) },
    );
  },
}));
beforeEach(() => {
  vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout', 'Date'] });
  asked = [];
});
afterEach(() => {
  cleanup();
  vi.useRealTimers();
});

const pass = (ms: number) => act(() => vi.advanceTimersByTimeAsync(ms));

function Chip({ draft }: { draft: NewThreadDraft }) {
  const options = useQuery({ ...optionsQuery(), enabled: false }).data;
  return options === undefined ? null : (
    <ModelChip draft={draft} change={vi.fn()} options={options} project={undefined} />
  );
}

function show(first: ThreadOptions, then: typeof answers, draft: Partial<NewThreadDraft> = {}) {
  answers = then;
  const client = new QueryClient();
  client.setQueryData(optionsQuery().queryKey, first);
  render(
    <QueryClientProvider client={client}>
      <Chip draft={{ ...emptyDraft(), ...draft }} />
    </QueryClientProvider>,
  );
}
const openMenu = () =>
  act(async () => {
    screen.getByTitle('Agent, model and reasoning').click();
    await Promise.resolve();
  });
const names = () => screen.getAllByRole('option').map((o) => o.textContent);

describe('what the person can use depends on the place (D6)', () => {
  it('OpenCode with a local model only: on this computer, not in a container', () => {
    const o = optionsWith('done', [OPUS, QWEN]);
    expect(agentUnavailable(o, 'opencode', 'host')).toBeNull();
    expect(agentUnavailable(o, 'opencode', 'remote')?.code).toBe('not_connected');
    expect(defaultAgentFor(o, 'host')).toBe('opencode');
    expect(defaultAgentFor(o, 'remote')).toBe('claude');
  });

  it('an agent without a listing here keeps the answer that holds everywhere', () => {
    expect(agentUnavailable(optionsWith('done', [QWEN]), 'claude', 'host')?.code).toBe(
      'not_connected',
    );
  });

  it('the chip names the local model here and asks for one in a container', async () => {
    const o = optionsWith('done', [OPUS, QWEN]);
    show(o, [o]);
    expect(screen.getByTitle('Agent, model and reasoning')).toHaveTextContent('qwen3.8:27b');
    cleanup();
    asked = [];
    const elsewhere = optionsWith('done', [OPUS, QWEN], 'lab-docker');
    show(elsewhere, [elsewhere]);
    expect(screen.getByTitle('Agent, model and reasoning')).toHaveTextContent('Select model');
    await openMenu();
    await pass(50);
    expect(asked).toEqual([]);
  });
});

describe('the check when a thread starts (D2)', () => {
  it('shows the last list at once, then a model pulled since; local and usable ones first', async () => {
    const pulled = model('ollama/qwen4:latest');
    show(optionsWith('done', [OPUS, QWEN]), [
      optionsWith('running', [OPUS, QWEN]),
      optionsWith('running', [OPUS, QWEN]),
      optionsWith('done', [OPUS, QWEN, pulled]),
    ]);
    await openMenu();
    await pass(50);
    expect(names()).toEqual(['qwen3.8:27bDefaultOn this computer', `claude-opus-5-5${NO_KEY}`]);
    expect(screen.getByRole('status')).toHaveTextContent('Checking what OpenCode has…');
    expect(asked).toEqual(['opencode']);
    await pass(2100);
    expect(asked).toEqual(['opencode', '-', '-']);
    expect(names()[1]).toContain('qwen4:latest');
    // Nothing to say once the check has ended: no progress line and no failure.
    expect(screen.queryByRole('status')).toBeNull();
    await pass(10_000);
    expect(asked).toHaveLength(3);
  });

  it('checks when OpenCode is the agent of the new thread, before the menu opens', async () => {
    const o = optionsWith('done', [QWEN]);
    show(o, [o], { agent: 'opencode' });
    await pass(50);
    expect(asked).toEqual(['opencode']);
  });

  it('checks again each time the menu opens, also while OpenCode is the agent', async () => {
    const o = optionsWith('done', [QWEN]);
    show(o, [o], { agent: 'opencode' });
    await pass(50);
    expect(asked).toEqual(['opencode']);
    await openMenu();
    await pass(50);
    expect(asked).toEqual(['opencode', 'opencode']);
    await openMenu(); // closes it
    await openMenu();
    await pass(50);
    expect(asked).toEqual(['opencode', 'opencode', 'opencode']);
  });

  it('opening the menu while a check runs starts no second one', async () => {
    show(
      optionsWith('done', [QWEN]),
      [optionsWith('running', [QWEN]), optionsWith('done', [QWEN])],
      { agent: 'opencode' },
    );
    await pass(50);
    await openMenu();
    await pass(50);
    expect(asked).toEqual(['opencode']);
    await pass(1000);
    expect(asked).toEqual(['opencode', '-']);
  });

  it('a new Wrapt without an account finds the local models by itself and starts on one', async () => {
    const fresh = optionsWith('done', [QWEN]);
    const agents = fresh.agents.map((a) => (a.agent === 'opencode' ? { ...a, host: null } : a));
    show({ ...fresh, agents }, [optionsWith('running', [OPUS]), optionsWith('done', [OPUS, QWEN])]);
    const chip = screen.getByTitle('Agent, model and reasoning');
    expect(chip).toHaveTextContent('Select model');
    await pass(1100);
    expect(asked).toEqual(['opencode', '-']);
    expect(chip).toHaveTextContent('qwen3.8:27b');
  });

  it('finds a first local model while OpenCode still says that no key is connected', async () => {
    show(
      optionsWith('done', [OPUS]),
      [optionsWith('running', [OPUS]), optionsWith('done', [OPUS, QWEN])],
      { agent: 'opencode' },
    );
    await openMenu();
    await pass(50);
    expect(screen.getByText('Not connected')).toBeVisible();
    expect(screen.getByRole('status')).toHaveTextContent('Checking what OpenCode has…');
    await pass(1100);
    expect(names()[0]).toContain('qwen3.8:27b');
  });

  it('a failed check keeps the last list, says so, and checks again only when asked', async () => {
    const o = optionsWith('done', [QWEN]);
    show(o, [optionsWith('failed', [QWEN]), optionsWith('done', [QWEN])]);
    await openMenu();
    await pass(50);
    expect(screen.getByText(/Could not check OpenCode\. This is its last list\./)).toBeVisible();
    expect(names()).toHaveLength(1);
    await pass(20_000);
    expect(asked).toEqual(['opencode']);
    await act(async () => {
      screen.getByRole('button', { name: 'Try again' }).click();
      await Promise.resolve();
    });
    await pass(50);
    expect(asked).toEqual(['opencode', 'opencode']);
    expect(screen.queryByText(/Could not check OpenCode/)).toBeNull();
  });

  it('an answer that cannot be read keeps the last list and offers the check again', async () => {
    show(optionsWith('done', [QWEN]), ['unreadable']);
    await openMenu();
    await pass(50);
    expect(screen.getByText(/Could not check OpenCode/)).toBeVisible();
    expect(names()).toHaveLength(1);
  });

  it('a slow check is asked about less often, and one that never ends stops as failed', async () => {
    show(optionsWith('done', [QWEN]), [optionsWith('running', [QWEN])]);
    await openMenu();
    await pass(15_500);
    const quick = asked.length;
    expect(quick).toBeGreaterThanOrEqual(14);
    await pass(30_000);
    expect(asked.length - quick).toBeLessThanOrEqual(7);
    await pass(40_000);
    expect(screen.getByText(/Could not check OpenCode/)).toBeVisible();
    const ended = asked.length;
    await pass(20_000);
    expect(asked).toHaveLength(ended);
  });

  it('says when the chosen model is gone', async () => {
    const o = optionsWith('done', [QWEN]);
    show(o, [o], { agent: 'opencode', model: 'ollama/qwen4:latest' });
    await openMenu();
    await pass(50);
    const menu = screen.getByRole('dialog');
    expect(within(menu).getByText(/qwen4:latest is no longer listed/)).toBeVisible();
  });
});
