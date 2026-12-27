import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { act, cleanup, render, screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { fakeUi, makeBoardStore } from '../test-support';

const moduleRequest = vi.fn<(...args: unknown[]) => unknown>();
/** The plugins the availability mock reports as not enabled. */
const off = new Set<string>();
vi.mock('@/shell/sdk', () => ({
  moduleRequest: (...args: unknown[]) => moduleRequest(...args),
  usePluginEnabled: (plugin: string) => !off.has(plugin),
}));

const { AddWraptItem } = await import('./AddWraptItem');
const { parsePastedRef } = await import('./paste-ref');
const { searchWrapt } = await import('./wrapt-search');

const hit = (ref: string, title: string, kind: string) => ({
  ref,
  title,
  kind,
  chip: { status: null },
  highlights: {},
});
const response = {
  data: {
    groups: [
      { kind: 'task', total_estimate: 1, items: [hit('T-205', 'Fix checkout', 'task')] },
      { kind: 'board', total_estimate: 1, items: [hit('B-7', 'Retro', 'board')] },
    ],
  },
  error: undefined,
  response: { ok: true, status: 200 },
};

beforeEach(() => {
  off.clear();
  moduleRequest.mockReset();
  moduleRequest.mockResolvedValue(response);
});
afterEach(cleanup);

function renderBar(readOnly = false) {
  const ui = fakeUi(makeBoardStore(), {}, readOnly);
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  render(
    <QueryClientProvider client={client}>
      <AddWraptItem ui={ui} />
    </QueryClientProvider>,
  );
  return ui;
}

describe('searchWrapt (BD4 T4)', () => {
  it('searches through the shell search and keeps the entities a card can show', async () => {
    const hits = await searchWrapt(' checkout ');
    expect(moduleRequest).toHaveBeenCalledWith(
      'GET',
      '/api/v1/search',
      expect.objectContaining({ query: { q: 'checkout', group: 'kind', limit: 8 } }),
    );
    expect(hits).toEqual([{ ref: 'T-205', title: 'Fix checkout', kind: 'task' }]);
    expect(parsePastedRef('B-7')).toBeUndefined();
  });

  it('asks nothing for an empty query', async () => {
    expect(await searchWrapt('  ')).toEqual([]);
    expect(moduleRequest).not.toHaveBeenCalled();
  });
});

describe('Add Wrapt item (BD4 T4)', () => {
  it('is only there while the Card tool is active', () => {
    const ui = renderBar();
    expect(screen.queryByRole('search', { name: 'Add Wrapt item' })).toBeNull();
    act(() => {
      ui.setTool('card');
    });
    expect(screen.getByRole('search', { name: 'Add Wrapt item' })).toBeInTheDocument();
  });

  it('is not offered to a read-only person', () => {
    renderBar(true);
    expect(screen.queryByRole('search', { name: 'Add Wrapt item' })).toBeNull();
  });

  it('searches and puts the chosen entity on the board as a Wrapt card', async () => {
    const ui = renderBar();
    act(() => {
      ui.setTool('card');
    });
    await userEvent.type(screen.getByRole('textbox', { name: 'Add Wrapt item' }), 'checkout');
    await userEvent.click(await screen.findByRole('button', { name: /T-205/ }));
    const item = ui.session.store.sortedItems()[0];
    expect(item?.t).toBe('ref_card');
    expect(item?.d['ref']).toBe('T-205');
    expect(ui.state.get().tool).toBe('select');
  });
});

describe('the prompt names only the plugins that are enabled (PL7 Notes)', () => {
  const prompt = (): string =>
    screen.getByRole('textbox', { name: 'Add Wrapt item' }).getAttribute('placeholder') ?? '';

  it.each([
    [[], 'Add Wrapt item: search tasks, notes, meetings… (/)'],
    [['notes'], 'Add Wrapt item: search tasks, meetings… (/)'],
    [['meetings'], 'Add Wrapt item: search tasks, notes… (/)'],
    [['notes', 'meetings'], 'Add Wrapt item: search tasks… (/)'],
  ])('with %j not enabled', (disabled, expected) => {
    for (const id of disabled) off.add(id);
    const ui = renderBar();
    act(() => {
      ui.setTool('card');
    });
    expect(prompt()).toBe(expected);
  });
});
