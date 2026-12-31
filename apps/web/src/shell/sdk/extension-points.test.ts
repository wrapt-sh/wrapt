import { describe, expect, expectTypeOf, it, vi } from 'vitest';
import { contributionsTo } from './extension-points';
import {
  contribute,
  defineExtensionPoint,
  notesSkinPoint,
  taskExtrasPoint,
  type ExtensionPoint,
  type NotesSkin,
} from './index';

const widget = defineExtensionPoint<{ name: string }>('acme.widget', '1');
const skin = defineExtensionPoint<{ label: string }>('acme.skin', '1', { slot: 'single' });

describe('defineExtensionPoint', () => {
  it('declares a multi-slot point unless told otherwise', () => {
    expect(widget).toEqual({ id: 'acme.widget', version: '1', slot: 'multi' });
    expect(skin.slot).toBe('single');
  });

  it('carries the contract type', () => {
    expectTypeOf(widget).toEqualTypeOf<ExtensionPoint<{ name: string }>>();
    // @ts-expect-error -- not what the point takes
    contribute(widget, { title: 'x' });
  });
});

describe('contributionsTo', () => {
  it('returns what every module adds, in module order', () => {
    const found = contributionsTo(
      [
        {
          id: 'zed',
          contributes: [contribute(widget, { name: 'z1' }), contribute(widget, { name: 'z2' })],
        },
        { id: 'plain' },
        {
          id: 'acme',
          contributes: [contribute(skin, { label: 's' }), contribute(widget, { name: 'a' })],
        },
      ],
      widget,
    );
    expect(found).toEqual([
      { module: 'zed', impl: { name: 'z1' } },
      { module: 'zed', impl: { name: 'z2' } },
      { module: 'acme', impl: { name: 'a' } },
    ]);
  });

  it('leaves out what was made for another version of the point', () => {
    const v2 = defineExtensionPoint<{ name: string }>('acme.widget', '2');
    const modules = [
      { id: 'old', contributes: [contribute(widget, { name: 'v1' })] },
      { id: 'new', contributes: [contribute(v2, { name: 'v2' })] },
    ];
    expect(contributionsTo(modules, widget).map((c) => c.module)).toEqual(['old']);
    expect(contributionsTo(modules, v2).map((c) => c.module)).toEqual(['new']);
  });

  it('gives a single-slot point to the first module only, and says so once', () => {
    const said = vi.spyOn(console, 'error').mockImplementation(() => undefined);
    // Its author left out that the point is for one, so the loader could not know.
    const forgot = defineExtensionPoint<{ label: string }>('acme.skin', '1');
    const modules = [
      { id: 'a', contributes: [contribute(skin, { label: 'a' })] },
      { id: 'b', contributes: [contribute(forgot, { label: 'b' })] },
    ];
    expect(contributionsTo(modules, skin).map((c) => c.module)).toEqual(['a']);
    expect(contributionsTo(modules, skin)).toHaveLength(1);
    expect(said).toHaveBeenCalledExactlyOnceWith(
      'The extension point "acme.skin" takes one contributor and "a" already provides it; what "b" adds to it is refused.',
    );
    said.mockRestore();
  });

  it('reads taskExtras as a contribution to the tasks.extras point', () => {
    const Section = () => null;
    const Chip = () => null;
    const modules = [
      { id: 'ab', taskExtras: { Section } },
      { id: 'counters', contributes: [contribute(taskExtrasPoint, { Chip })] },
    ];
    expect(contributionsTo(modules, taskExtrasPoint)).toEqual([
      { module: 'ab', impl: { Section } },
      { module: 'counters', impl: { Chip } },
    ]);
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
});
