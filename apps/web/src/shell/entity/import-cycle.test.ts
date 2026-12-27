import { describe, expect, it } from 'vitest';

describe('entity link import order', () => {
  it('loads EntityLink before the shell services without a module-registry cycle', async () => {
    // A module manifest reaches EntityLink; if EntityLink reached `services.ts` again, the
    // registry would be read before `modules.ts` finished evaluating.
    const link = await import('./EntityLink');
    const services = await import('../services');
    expect(link.EntityLink).toBeTypeOf('function');
    expect(services.createDefaultShellServices().registry.modules.length).toBeGreaterThan(0);
  });

  it('keeps HoverCardHost off services.ts', async () => {
    const host = await import('./HoverCardHost');
    expect(host.HoverCardHost).toBeTypeOf('function');
  });
});
