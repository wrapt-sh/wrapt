import { describe, expect, it } from 'vitest';
import type { Command } from '../sdk';
import {
  composeGroups,
  countItems,
  effectiveActive,
  groupIds,
  initialState,
  kindLabel,
  orderKinds,
  parseQuery,
  reduce,
  shouldPopOnBackspace,
  statusMessage,
  type ComposeInput,
} from './model';
import type { PaletteItem } from './types';

const item = (id: string, kind: PaletteItem['kind'] = 'command'): PaletteItem => ({
  id,
  kind,
  title: id,
});
const compose = (over: Partial<ComposeInput>) =>
  composeGroups({
    mode: 'all',
    exact: [],
    recent: [],
    commands: { strong: [], weak: [] },
    entities: [],
    navigation: [],
    ...over,
  });
const ids = (over: Partial<ComposeInput>) => compose(over).map((g) => g.id);

describe('parseQuery', () => {
  it('a leading > selects the commands mode and is removed', () => {
    expect(parseQuery('>theme')).toEqual({ mode: 'commands', text: 'theme' });
    expect(parseQuery('  > theme')).toEqual({ mode: 'commands', text: 'theme' });
    expect(parseQuery('>')).toEqual({ mode: 'commands', text: '' });
  });
  it('anything else is the all mode with the text as typed', () => {
    expect(parseQuery('theme')).toEqual({ mode: 'all', text: 'theme' });
    expect(parseQuery('a > b')).toEqual({ mode: 'all', text: 'a > b' });
    expect(parseQuery('')).toEqual({ mode: 'all', text: '' });
  });
});

describe('group order', () => {
  const full: Omit<ComposeInput, 'mode'> = {
    exact: [item('ref:T-1', 'exact')],
    recent: [item('recent:T-2', 'recent')],
    commands: { strong: [item('cmd:a')], weak: [item('cmd:b')] },
    entities: [
      { kind: 'task', label: 'Tasks', items: [item('ent:T-3', 'entity')] },
      { kind: 'note', label: 'Notes', items: [item('ent:N-1', 'entity')] },
    ],
    navigation: [item('nav:home', 'nav')],
  };

  it('empty query: recent, then navigation', () => {
    expect(ids({ recent: full.recent, navigation: full.navigation })).toEqual([
      'recent',
      'navigation',
    ]);
  });

  it('a ref query: the exact ref first', () => {
    expect(
      ids({ exact: full.exact, entities: full.entities, navigation: full.navigation }),
    ).toEqual(['exact', 'entities:task', 'entities:note', 'navigation']);
  });

  it('a strong command match puts commands right after the exact ref; weak ones follow the entities', () => {
    expect(ids(full)).toEqual([
      'exact',
      'commands',
      'recent',
      'entities:task',
      'entities:note',
      'commands-more',
      'navigation',
    ]);
  });

  it('without a strong match the weak commands sit after the entities, under "Commands"', () => {
    const result = compose({ ...full, commands: { strong: [], weak: [item('cmd:b')] } });
    expect(result.map((g) => g.id)).toEqual([
      'exact',
      'recent',
      'entities:task',
      'entities:note',
      'commands',
      'navigation',
    ]);
    expect(result.find((g) => g.id === 'commands')?.label).toBe('Commands');
  });

  it('> limits the list to commands, strong ones first', () => {
    const result = compose({ ...full, mode: 'commands' });
    expect(result).toHaveLength(1);
    expect(result[0]?.items.map((i) => i.id)).toEqual(['cmd:a', 'cmd:b']);
  });

  it('Search for goes in its own group after navigation, and last in the commands after >', () => {
    const search = item('cmd:shell.search');
    const commands = { strong: [item('cmd:a')], weak: [], search };
    expect(ids({ commands, navigation: full.navigation, entities: full.entities })).toEqual([
      'commands',
      'entities:task',
      'entities:note',
      'navigation',
      'search',
    ]);
    const only = compose({ mode: 'commands', commands });
    expect(only[0]?.items.map((i) => i.id)).toEqual(['cmd:a', 'cmd:shell.search']);
  });

  it('"Ask: …" is last, in its own group after "Search for …", and never after > (HL7)', () => {
    const search = item('cmd:shell.search');
    const ask = item('ask', 'ask');
    const commands = { strong: [], weak: [item('cmd:b')], search };
    const result = compose({ commands, navigation: full.navigation, ask: [ask] });
    expect(result.map((g) => g.id)).toEqual(['commands', 'navigation', 'search', 'ask']);
    expect(result.at(-1)).toMatchObject({ label: 'Ask', items: [ask] });
    const only = compose({ mode: 'commands', commands, ask: [ask] });
    expect(only.flatMap((g) => g.items.map((i) => i.id))).toEqual(['cmd:b', 'cmd:shell.search']);
  });

  it('empty groups are dropped', () => {
    expect(compose({})).toEqual([]);
  });
});

describe('entity kinds', () => {
  const modules = [
    { kinds: ['task'] },
    { kinds: ['meeting'] },
    { kinds: ['experiment', 'flag'] },
    { kinds: ['company', 'person', 'deal'] },
  ];
  it('follow the module order, then the manifest refs order', () => {
    expect(orderKinds(modules, ['person', 'flag', 'task', 'experiment'])).toEqual([
      'task',
      'experiment',
      'flag',
      'person',
    ]);
  });
  it('kinds the registry does not know come last, in arrival order', () => {
    expect(orderKinds(modules, ['zeta', 'task', 'alpha'])).toEqual(['task', 'zeta', 'alpha']);
  });
  it('labels are plural', () => {
    expect(kindLabel('task')).toBe('Tasks');
    expect(kindLabel('company')).toBe('Companies');
    expect(kindLabel('person')).toBe('People');
    expect(kindLabel('note')).toBe('Notes');
  });
});

describe('selection by item id', () => {
  const sel = (activeId: string | null, moved: boolean) => ({ activeId, moved });
  it('the first item is active until the user moves', () => {
    expect(effectiveActive(['a', 'b'], sel(null, false))).toBe('a');
    // A new first item (a group inserted above) takes over while nothing was moved.
    expect(effectiveActive(['x', 'a', 'b'], sel(null, false))).toBe('x');
    expect(effectiveActive(['x', 'a', 'b'], sel('a', false))).toBe('x');
  });
  it('a moved selection stays on the same id when results change', () => {
    expect(effectiveActive(['a', 'b', 'c'], sel('b', true))).toBe('b');
    expect(effectiveActive(['x', 'y', 'a', 'b', 'c'], sel('b', true))).toBe('b');
  });
  it('falls back to the first item when the id is gone', () => {
    expect(effectiveActive(['x', 'y'], sel('b', true))).toBe('x');
  });
  it('nothing is active without items', () => {
    expect(effectiveActive([], sel('a', true))).toBeNull();
  });
});

describe('state: query, sub-pages and selection', () => {
  const parent: Command = { id: 'x.assign', title: 'Assign to…', children: () => [] };

  it('a query change resets the selection to the first item', () => {
    let state = reduce(initialState(), { type: 'active', id: 'b' });
    expect(state.selection).toEqual({ activeId: 'b', moved: true });
    state = reduce(state, { type: 'query', query: 'x' });
    expect(state.selection).toEqual({ activeId: null, moved: false });
    expect(state.query).toBe('x');
  });

  it('push opens a page with an empty query and remembers the parent', () => {
    let state = reduce(initialState('ass'), { type: 'query', query: 'ass' });
    state = reduce(state, {
      type: 'push',
      command: parent,
      path: ['x.assign'],
      active: 'cmd:x.assign',
    });
    expect(state.pages).toHaveLength(1);
    expect(state.query).toBe('');
    expect(state.selection.moved).toBe(false);
  });

  it('pop restores the parent query and highlights the parent item again', () => {
    let state = reduce(initialState(), { type: 'query', query: 'ass' });
    state = reduce(state, {
      type: 'push',
      command: parent,
      path: ['x.assign'],
      active: 'cmd:x.assign',
    });
    state = reduce(state, { type: 'query', query: 'ma' });
    state = reduce(state, { type: 'query', query: '' });
    expect(shouldPopOnBackspace(state)).toBe(true);
    state = reduce(state, { type: 'pop' });
    expect(state.pages).toHaveLength(0);
    expect(state.query).toBe('ass');
    expect(state.selection).toEqual({ activeId: 'cmd:x.assign', moved: true });
  });

  it('Backspace pops only on an empty input with a page open', () => {
    expect(shouldPopOnBackspace(initialState())).toBe(false);
    const open = reduce(initialState(), {
      type: 'push',
      command: parent,
      path: ['x.assign'],
      active: null,
    });
    expect(shouldPopOnBackspace(open)).toBe(true);
    expect(shouldPopOnBackspace(reduce(open, { type: 'query', query: 'a' }))).toBe(false);
  });

  it('truncate cuts the stack and restores the query of the first page it removed', () => {
    let state = reduce(initialState(), { type: 'query', query: 'ass' });
    const push = { type: 'push' as const, command: parent, path: ['x.assign'], active: null };
    state = reduce(state, push);
    state = reduce(state, { type: 'query', query: 'mid' });
    state = reduce(state, { ...push, path: ['x.assign', 'x.b'] });
    expect(reduce(state, { type: 'truncate', length: 1 })).toMatchObject({
      query: 'mid',
      pages: [{ path: ['x.assign'] }],
    });
    expect(reduce(state, { type: 'truncate', length: 0 })).toMatchObject({
      query: 'ass',
      pages: [],
    });
    expect(reduce(state, { type: 'truncate', length: 2 })).toBe(state);
  });

  it('pop on the root page changes nothing', () => {
    const state = initialState('q');
    expect(reduce(state, { type: 'pop' })).toBe(state);
  });
});

describe('result count', () => {
  it('counts items and words the live region', () => {
    const groups = compose({ navigation: [item('a'), item('b')], recent: [item('c')] });
    expect(countItems(groups)).toBe(3);
    expect(groupIds(groups)).toEqual(['c', 'a', 'b']);
    expect(statusMessage(3, false)).toBe('3 results');
    expect(statusMessage(1, false)).toBe('1 result');
    expect(statusMessage(0, false)).toBe('No results');
    expect(statusMessage(0, true)).toBe('Searching…');
    expect(statusMessage(4, true)).toBe('4 results');
    expect(statusMessage(2, false, true)).toBe('Search failed. Showing local results only.');
    expect(statusMessage(2, true, true)).toBe('2 results');
  });
});
