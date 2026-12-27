import { describe, expect, it } from 'vitest';
import { modules } from '@/modules';
import { resolveRefRoute } from '@/shell/refs/resolve-route';
import { createModuleRegistry } from '@/shell/registry';

/*
 * How the shell sees the Campaigns refs (CM2 W4): `/r/MC-1` and `?peek=MC-1` go through the
 * registry. The shell internals needed here may not be imported by the module's own tests.
 */
const registry = createModuleRegistry(modules);
const ON = { role: 'member' as const, features: ['campaigns.enabled'] };

describe('the MC ref in the shell', () => {
  it('redirects /r/MC-1 to the campaign page', () => {
    expect(resolveRefRoute({ splat: 'MC-1' }, registry, ON)).toEqual({
      kind: 'redirect',
      to: '/campaigns/$key',
      params: { key: 'MC-1' },
      search: {},
      hash: undefined,
    });
  });

  it('has a chip glyph, a hover card and a peek that renders its own title', () => {
    const spec = registry.refSpecFor('MC');
    expect(spec).toMatchObject({
      kind: 'campaign',
      collection: 'campaigns',
      peekRendersTitle: true,
    });
    expect(spec?.ChipIcon).toBeDefined();
    expect(spec?.HoverCard).toBeDefined();
    expect(spec?.Peek).toBeDefined();
  });

  it('treats MC- as an unknown prefix while the module is off', () => {
    expect(
      resolveRefRoute({ splat: 'MC-1' }, registry, { role: 'member', features: [] }).kind,
    ).toBe('resolve');
  });
});
