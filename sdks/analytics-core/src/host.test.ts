import { describe, expect, it } from 'vitest';
import type { HxModule, ModuleHost } from './host.ts';

describe('ModuleHost', () => {
  it('can be implemented and consumed by a module', () => {
    const events: string[] = [];
    const host: ModuleHost = {
      ids: () => ({ groups: {} }),
      consent: () => ({
        analytics: 'granted',
        ad_storage: 'unknown',
        ad_user_data: 'unknown',
        ad_personalization: 'unknown',
      }),
      mode: () => 'full',
      mayUseDevice: () => true,
      track: (event) => {
        events.push(event);
      },
      onChange: () => () => undefined,
    };
    const mod: HxModule = {
      name: 'demo',
      setup(h) {
        h.track('demo_loaded', {});
      },
    };
    mod.setup(host);
    expect(events).toEqual(['demo_loaded']);
  });
});
