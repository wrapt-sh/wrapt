import { describe, expect, expectTypeOf, it } from 'vitest';
import {
  createExtensionRegistry,
  defineExtensionPoint,
  ExtensionPointError,
  notesSkinPoint,
  type ExtensionPoint,
  type NotesSkin,
} from './index';

const ORDER = ['shell', 'notes', 'notes-docs-look', 'acme', 'zed'];

const registryWith = (enabled: ReadonlySet<string> = new Set(ORDER)) =>
  createExtensionRegistry({ order: ORDER, isEnabled: (id) => enabled.has(id) });

const widget = defineExtensionPoint<{ name: string }>('acme.widget', '1');
const skin = defineExtensionPoint<{ label: string }>('acme.skin', '1', { slot: 'single' });

describe('defineExtensionPoint', () => {
  it('declares a multi-slot point unless told otherwise', () => {
    expect(widget).toEqual({ id: 'acme.widget', version: '1', slot: 'multi' });
    expect(skin.slot).toBe('single');
  });

  it('carries the contract type', () => {
    expectTypeOf(widget).toEqualTypeOf<ExtensionPoint<{ name: string }>>();
  });
});

describe('contribute and resolve', () => {
  it('refuses to resolve a point as another version than its contributions were made for', () => {
    const registry = registryWith();
    registry.contribute(widget, 'acme', { name: 'v1 impl' });
    const v2 = defineExtensionPoint<{ title: string }>('acme.widget', '2');
    expect(() => registry.resolve(v2)).toThrow(ExtensionPointError);
    expect(registry.resolve(widget)).toHaveLength(1);
  });

  it('returns nothing for a point nobody contributed to', () => {
    expect(registryWith().resolve(widget)).toEqual([]);
  });

  it('returns every contribution of a multi-slot point in lock order, not in contribution order', () => {
    const registry = registryWith();
    registry.contribute(widget, 'zed', { name: 'from zed' });
    registry.contribute(widget, 'notes', { name: 'from notes' });
    registry.contribute(widget, 'acme', { name: 'from acme' });
    expect(registry.resolve(widget).map((c) => [c.pluginId, c.impl.name])).toEqual([
      ['notes', 'from notes'],
      ['acme', 'from acme'],
      ['zed', 'from zed'],
    ]);
  });

  it('keeps the order of several contributions of one plugin', () => {
    const registry = registryWith();
    registry.contribute(widget, 'acme', { name: 'first' });
    registry.contribute(widget, 'notes', { name: 'other' });
    registry.contribute(widget, 'acme', { name: 'second' });
    expect(registry.resolve(widget).map((c) => c.impl.name)).toEqual(['other', 'first', 'second']);
  });

  it('keeps points apart', () => {
    const registry = registryWith();
    registry.contribute(widget, 'acme', { name: 'w' });
    registry.contribute(skin, 'zed', { label: 's' });
    expect(registry.resolve(widget).map((c) => c.pluginId)).toEqual(['acme']);
    expect(registry.resolve(skin).map((c) => c.pluginId)).toEqual(['zed']);
  });
});

describe('single-slot points', () => {
  it('take one contributor', () => {
    const registry = registryWith();
    registry.contribute(skin, 'acme', { label: 'a' });
    expect(registry.resolve(skin).map((c) => c.impl.label)).toEqual(['a']);
  });

  it('refuse a second contributor, another plugin or the same one', () => {
    const registry = registryWith();
    registry.contribute(skin, 'acme', { label: 'a' });
    expect(() => {
      registry.contribute(skin, 'zed', { label: 'z' });
    }).toThrow(/takes one contributor.*"acme".*"zed" is refused/);
    expect(() => {
      registry.contribute(skin, 'acme', { label: 'again' });
    }).toThrow(ExtensionPointError);
    // The first contribution is untouched.
    expect(registry.resolve(skin).map((c) => c.impl.label)).toEqual(['a']);
  });
});

describe('plugins that are not enabled', () => {
  it('have their contributions ignored, and counted again when enabled', () => {
    const enabled = new Set(ORDER);
    const registry = registryWith(enabled);
    registry.contribute(widget, 'notes', { name: 'n' });
    registry.contribute(widget, 'acme', { name: 'a' });
    enabled.delete('notes');
    expect(registry.resolve(widget).map((c) => c.pluginId)).toEqual(['acme']);
    enabled.add('notes');
    expect(registry.resolve(widget).map((c) => c.pluginId)).toEqual(['notes', 'acme']);
  });

  it('free nothing for a single-slot point: the disabled contributor still holds the slot', () => {
    const enabled = new Set(ORDER);
    const registry = registryWith(enabled);
    registry.contribute(skin, 'acme', { label: 'a' });
    enabled.delete('acme');
    expect(registry.resolve(skin)).toEqual([]);
    expect(() => {
      registry.contribute(skin, 'zed', { label: 'z' });
    }).toThrow(ExtensionPointError);
  });
});

describe('rules', () => {
  it('refuses a plugin that is not in the lock', () => {
    expect(() => {
      registryWith().contribute(widget, 'stranger', { name: 's' });
    }).toThrow(/"stranger".*"acme.widget".*not in the lock/);
  });

  it('refuses the same point id under another version or slot kind', () => {
    const registry = registryWith();
    registry.contribute(widget, 'acme', { name: 'a' });
    const v2 = defineExtensionPoint<{ name: string }>('acme.widget', '2');
    expect(() => {
      registry.contribute(v2, 'zed', { name: 'z' });
    }).toThrow(/declared as multi v1 and again as multi v2/);
    const single = defineExtensionPoint<{ name: string }>('acme.widget', '1', { slot: 'single' });
    expect(() => {
      registry.contribute(single, 'zed', { name: 'z' });
    }).toThrow(/declared as multi v1 and again as single v1/);
  });
});

describe('notes.skin', () => {
  it('is declared in the SDK as a single-slot point, version 1', () => {
    expect(notesSkinPoint).toEqual({ id: 'notes.skin', version: '1', slot: 'single' });
  });

  it('has a contract with a label and the list and editor chrome', () => {
    expectTypeOf<NotesSkin>().toHaveProperty('label').toEqualTypeOf<string>();
    expectTypeOf<NotesSkin>().toHaveProperty('ListChrome');
    expectTypeOf<NotesSkin>().toHaveProperty('EditorChrome');
  });

  it('has no contributor in a fresh registry', () => {
    expect(registryWith().resolve(notesSkinPoint)).toEqual([]);
  });

  it('still resolves a skin of another plugin while Notes is not enabled (PL7 Notes)', () => {
    const registry = registryWith(new Set(ORDER.filter((id) => id !== 'notes')));
    const chrome = { label: 'Docs look' } as NotesSkin;
    registry.contribute(notesSkinPoint, 'notes-docs-look', chrome);
    expect(registry.resolve(notesSkinPoint).map((c) => [c.pluginId, c.impl])).toEqual([
      ['notes-docs-look', chrome],
    ]);
  });
});
