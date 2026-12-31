import { entityKey } from '@wrapt/api-client/query';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { entryOf, installed, memoryLoader } from '@/test/fixtures/run-time-plugins';
import { defineModule } from '@/shell/sdk';
import { pluginsKey, pluginsWithScreens } from './installed';
import { loadPluginScreens } from './load';

const core = defineModule({
  id: 'threads',
  label: 'Threads',
  icon: 'threads',
  basePath: '/threads',
  nav: { placement: 'top', order: 40 },
  refs: [
    {
      prefix: 'TH',
      kind: 'thread',
      collection: 'threads',
      route: (ref) => ({ to: '/threads/$ref', params: { ref } }),
      entityQuery: (ref) => ({
        queryKey: entityKey('threads', ref) as ['threads', 'entity', string],
      }),
      ChipIcon: () => null,
    },
  ],
});
const kinds = (screens: Awaited<ReturnType<typeof loadPluginScreens>>) =>
  Object.fromEntries([...screens.problems].map(([id, p]) => [id, p.kind]));

beforeEach(() => {
  vi.spyOn(console, 'error').mockImplementation(() => undefined);
});
afterEach(() => {
  vi.restoreAllMocks();
  vi.useRealTimers();
});

describe('loadPluginScreens', () => {
  it('returns the manifests and routes, each manifest with the id of its plugin', async () => {
    const { loader, asked } = memoryLoader({ counters: entryOf('counters') });
    const screens = await loadPluginScreens([installed('counters')], [core], loader);
    expect(screens.modules).toMatchObject([{ id: 'counters', plugin: 'counters' }]);
    expect(screens.routes).toHaveLength(2);
    expect(screens.problems.size).toBe(0);
    expect(asked.sort()).toEqual([
      '/plugins/counters/1.0.0/entry.js',
      '/plugins/counters/1.0.0/style.css',
      'shared',
    ]);
  });

  it('asks for all files at once, and runs no code before the shared libraries are there', async () => {
    const { loader, asked } = memoryLoader({ a: entryOf('a'), b: entryOf('b') });
    let provide: () => void = () => undefined;
    loader.provideShared = () => new Promise((resolve) => (provide = resolve));
    const done = loadPluginScreens([installed('a'), installed('b')], [core], loader);
    expect(loader.preload).toHaveBeenCalledExactlyOnceWith([
      '/plugins/a/1.0.0/entry.js',
      '/plugins/a/1.0.0/part.js',
      '/plugins/b/1.0.0/entry.js',
      '/plugins/b/1.0.0/part.js',
    ]);
    await Promise.resolve();
    expect(asked).toEqual(['/plugins/a/1.0.0/style.css', '/plugins/b/1.0.0/style.css']);
    provide();
    expect((await done).modules.map((m) => m.id)).toEqual(['a', 'b']);
  });

  it.each([
    ['1.0.0', 'newer'],
    ['0.0.9', 'older'],
    ['0.1.7', 'newer'],
    ['soon', 'older'],
  ])('refuses a plugin of SDK %s and asks for none of its files', async (sdk, kind) => {
    const { loader, asked } = memoryLoader({ counters: entryOf('counters') });
    const screens = await loadPluginScreens([installed('counters', { sdk })], [core], loader);
    expect(kinds(screens)).toEqual({ counters: kind });
    expect(screens.problems.get('counters')?.detail).toContain(sdk);
    expect(asked).toEqual([]);
    expect(loader.preload).toHaveBeenCalledWith([]);
  });

  it('puts a stand-in into the menu for a plugin that cannot be reached, and loads the others', async () => {
    const { loader } = memoryLoader({ b: entryOf('b') });
    const screens = await loadPluginScreens([installed('a'), installed('b')], [core], loader);
    expect(kinds(screens)).toEqual({ a: 'unreachable' });
    expect(screens.modules.map((m) => m.id)).toEqual(['b', 'a']);
    expect(screens.modules[1]).toMatchObject({
      label: 'A',
      icon: 'a',
      basePath: '/a',
      plugin: 'a',
    });
    expect(screens.routes).toHaveLength(2);
  });

  it('does not wait for a plugin for longer than its time', async () => {
    vi.useFakeTimers();
    const { loader } = memoryLoader({ b: entryOf('b') });
    const importEntry = loader.importEntry;
    loader.importEntry = (url) =>
      url.includes('/a/') ? new Promise(() => undefined) : importEntry(url);
    const done = loadPluginScreens([installed('a'), installed('b')], [core], loader);
    await vi.advanceTimersByTimeAsync(10_000);
    const screens = await done;
    expect(kinds(screens)).toEqual({ a: 'unreachable' });
    expect(screens.problems.get('a')?.detail).toBe('no answer after 10 seconds');
  });

  it('calls a plugin broken when its code throws, has no lists or leaves its place', async () => {
    const elsewhere = entryOf('elsewhere');
    const { loader } = memoryLoader({
      throws: new ReferenceError('window2 is not defined'),
      typo: new TypeError('undefined is not a function'),
      empty: {},
      strays: { ...entryOf('strays'), routes: elsewhere.routes },
    });
    const screens = await loadPluginScreens(
      ['throws', 'typo', 'empty', 'strays'].map((id) => installed(id)),
      [core],
      loader,
    );
    expect(kinds(screens)).toEqual({
      throws: 'broken',
      typo: 'broken',
      empty: 'broken',
      strays: 'broken',
    });
    expect(screens.problems.get('strays')?.detail).toBe(
      'Its page "/elsewhere/" is outside of /strays.',
    );
    expect(screens.routes).toEqual([]);
  });

  it('keeps the app when a plugin claims what is taken, and the first of two that clash', async () => {
    const thief = {
      ...core.refs[0],
      entityQuery: () => ({ queryKey: ['thief', 'entity', 'TH-1'] }),
    };
    const { loader } = memoryLoader({
      thief: entryOf('thief', { refs: [thief as never] }),
      first: entryOf('first', { launch: [] }),
      second: entryOf('second', { id: 'first', basePath: '/second' }),
    });
    const screens = await loadPluginScreens(
      [installed('thief'), installed('first'), installed('second')],
      [core],
      loader,
    );
    expect(kinds(screens)).toEqual({ thief: 'broken', second: 'broken' });
    expect(screens.problems.get('thief')?.detail).toContain('TH');
    expect(screens.modules.map((m) => m.id)).toEqual(['first', 'thief', 'second']);
  });

  it('never throws for a stand-in whose place is taken', async () => {
    const { loader } = memoryLoader({});
    const taken = installed('threads');
    const screens = await loadPluginScreens([taken], [core], loader);
    expect(kinds(screens)).toEqual({ threads: 'unreachable' });
    expect(screens.modules).toEqual([]);
  });
});

describe('the plugins of the start data', () => {
  it('are none when the server says nothing about them or something else', () => {
    for (const plugins of [
      undefined,
      null,
      'x',
      [null, 1, {}, { id: 'a' }, { id: 'b', web: {} }],
    ]) {
      expect(pluginsWithScreens({ plugins })).toEqual([]);
    }
  });

  it('leave out one whose description is damaged, and the others still load', async () => {
    const good = installed('counters');
    const { web } = installed('bad');
    const without = (key: keyof typeof web) =>
      Object.fromEntries(Object.entries(web).filter(([name]) => name !== key));
    const damaged = [
      without('sdk'),
      without('preload'),
      { ...web, preload: [null] },
      { ...web, styles: [7] },
      { ...web, modules: [null] },
      { ...web, modules: [{ id: 'bad' }] },
      // Only files of this plugin.
      { ...web, entry: '/plugins/counters/1.0.0/entry.js' },
      { ...web, entry: 'https://other.example/entry.js' },
      { ...web, preload: ['/plugins/bad/../counters/part.js'] },
    ];
    for (const value of damaged) {
      const plugins = [{ id: 'bad', name: 'Bad', version: '1.0.0', web: value }, good];
      const { loader } = memoryLoader({ counters: entryOf('counters') });
      const found = pluginsWithScreens({ plugins });
      expect(found, JSON.stringify(value)).toEqual([good]);
      const screens = await loadPluginScreens(found, [core], loader);
      expect(screens.modules).toHaveLength(1);
    }
  });

  it('have a key that changes with the version', () => {
    const plugin = installed('counters');
    expect(pluginsKey({ plugins: [plugin, installed('a')] })).toBe('a@1.0.0 counters@1.0.0');
    expect(pluginsKey({ plugins: [{ ...plugin, version: '1.0.1' }] })).toBe('counters@1.0.1');
  });
});
