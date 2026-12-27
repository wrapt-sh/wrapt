import { describe, expect, it } from 'vitest';
import { modules } from '@/modules';
import { createModuleRegistry } from '@/shell/registry';

const manifest = modules.find((m) => m.id === 'loops');
if (!manifest) throw new Error('the loops module is not registered');

describe('loops manifest in the registry (AG7b B1)', () => {
  it('is accepted by the registry with the L ref', () => {
    const registry = createModuleRegistry([manifest]);
    expect(registry.get('loops')).toBe(manifest);
    expect(registry.refSpecFor('L')?.kind).toBe('loop');
  });

  it('is hidden without the loops.enabled feature', () => {
    const registry = createModuleRegistry([manifest]);
    expect(registry.visibleModules({ role: 'admin', features: [] })).toEqual([]);
    expect(registry.visibleModules({ role: 'member', features: ['loops.enabled'] })).toEqual([
      manifest,
    ]);
  });
});
