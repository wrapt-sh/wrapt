import { describe, expect, it, vi } from 'vitest';
import { NAV } from '../nav.config';
import { buildNav } from '../nav/model';
import { createModuleRegistry } from '../registry';
import { fixtureModules } from '@/test/fixtures/modules';
import type { ModuleId } from '../sdk';
import { createGlobalBindings, MODULE_SEQUENCE_KEYS } from './global-shortcuts';
import { createShortcutRegistry } from './registry';

const deps = (role: 'admin' | 'guest') => {
  const registry = createModuleRegistry(fixtureModules);
  const viewer = { role };
  const visible = new Set(registry.visibleModules(viewer).map((m) => m.id));
  return {
    nav: buildNav(registry, NAV, viewer),
    isVisible: (id: ModuleId) => visible.has(id),
    go: vi.fn(),
    togglePalette: vi.fn(),
    openHelp: vi.fn(),
  };
};

describe('global bindings', () => {
  it('register without duplicates or sequence clashes, for every platform and role', () => {
    for (const platform of ['mac', 'other'] as const) {
      for (const role of ['admin', 'guest'] as const) {
        const registry = createShortcutRegistry({
          platform,
          now: () => 0,
          singleKeyEnabled: () => true,
        });
        const bindings = createGlobalBindings(deps(role));
        expect(() => {
          for (const b of bindings) registry.register(b);
        }).not.toThrow();
        expect(new Set(bindings.map((b) => b.keys)).size).toBe(bindings.length);
      }
    }
  });

  it('binds mod+j (Ask from anywhere) only where Ask is offered, without clashes', () => {
    expect(createGlobalBindings(deps('admin')).map((b) => b.keys)).not.toContain('mod+j');
    const toggleAsk = vi.fn();
    const bindings = createGlobalBindings({ ...deps('admin'), toggleAsk });
    const ask = bindings.find((b) => b.keys === 'mod+j');
    expect(ask).toMatchObject({ id: 'global.ask', scope: 'global', group: 'General' });
    for (const platform of ['mac', 'other'] as const) {
      const registry = createShortcutRegistry({
        platform,
        now: () => 0,
        singleKeyEnabled: () => true,
      });
      expect(() => {
        for (const b of bindings) registry.register(b);
      }).not.toThrow();
      registry.pushScope('overlay:palette');
      registry.dispatch({
        key: 'j',
        code: 'KeyJ',
        ctrlKey: platform === 'other',
        metaKey: platform === 'mac',
        altKey: false,
        shiftKey: false,
        defaultPrevented: false,
        target: document.body,
        preventDefault: () => undefined,
      });
    }
    expect(toggleAsk).toHaveBeenCalledTimes(2);
  });

  it('gives each module one letter, all distinct and none of h, i, y', () => {
    const letters = Object.values(MODULE_SEQUENCE_KEYS);
    expect(new Set(letters).size).toBe(letters.length);
    for (const reserved of ['h', 'i', 'y']) expect(letters).not.toContain(reserved);
  });

  it('binds every module for an admin and drops the ones a guest cannot see', () => {
    const admin = createGlobalBindings(deps('admin')).map((b) => b.keys);
    expect(admin).toEqual(expect.arrayContaining(['g l', 'g c', 'g y', 'g t']));
    const guest = createGlobalBindings(deps('guest')).map((b) => b.keys);
    expect(guest).not.toContain('g c');
    expect(guest).toContain('g i');
  });

  it('drops g t and g y while Tasks is not in the navigation (PL7)', () => {
    const base = deps('admin');
    const registry = createModuleRegistry(fixtureModules);
    // A plugin that is not enabled is absent from the navigation model, like a disabled module.
    const nav = buildNav(registry, NAV, { role: 'admin' }, ['tasks']);
    const keys = createGlobalBindings({ ...base, nav }).map((b) => b.keys);
    expect(keys).not.toContain('g t');
    expect(keys).not.toContain('g y');
    expect(keys).toContain('g l');
  });
});
