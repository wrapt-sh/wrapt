import { describe, expect, it } from 'vitest';
import { modules } from '@/modules';
import { NAV } from '@/shell/nav.config';
import { buildNav } from '@/shell/nav/model';
import { resolveRefRoute } from '@/shell/refs/resolve-route';
import { createModuleRegistry } from '@/shell/registry';
import type { Role } from '@/shell/sdk';

/*
 * How the shell sees the Notes module (WK2b D3). These checks need shell internals, which a module's
 * own tests may not import, so they live with the mocks. `pnpm module-check notes` and `routes:check`
 * run in CI as commands; the manifest's own facts are in `modules/notes/manifest.test.ts`.
 */
const registry = createModuleRegistry(modules);
const viewer = (features: readonly string[], role: Role = 'member') => ({ role, features });
const ON = viewer(['notes.enabled']);
const OFF = viewer([]);

describe('the Notes module in the shell', () => {
  it('shows Notes in the owner order when notes.enabled is on', () => {
    const top = buildNav(registry, NAV, ON).top.map((i) => i.id);
    expect(top).toContain('notes');
    expect(top.indexOf('tasks')).toBeLessThan(top.indexOf('notes'));
    expect(buildNav(registry, NAV, ON).top.find((i) => i.id === 'notes')).toMatchObject({
      label: 'Notes',
      to: '/notes',
    });
  });

  it('hides Notes without notes.enabled', () => {
    expect(buildNav(registry, NAV, OFF).top.map((i) => i.id)).not.toContain('notes');
  });

  it('redirects /r/N-4 to /notes/N-4', () => {
    const result = resolveRefRoute({ splat: 'N-4' }, registry, ON);
    expect(result).toEqual({
      kind: 'redirect',
      to: '/notes/$key',
      params: { key: 'N-4' },
      search: {},
      hash: undefined,
    });
  });

  it('keeps the anchor of /r/N-4#7f3a9c2b1e', () => {
    expect(resolveRefRoute({ splat: 'N-4', hash: '7f3a9c2b1e' }, registry, ON)).toMatchObject({
      kind: 'redirect',
      to: '/notes/$key',
      hash: '7f3a9c2b1e',
    });
    expect(resolveRefRoute({ splat: 'N-4#7f3a9c2b1e' }, registry, ON)).toMatchObject({
      kind: 'redirect',
      to: '/notes/$key',
      hash: '7f3a9c2b1e',
    });
  });

  it('treats N- as an unknown prefix while the module is off', () => {
    expect(resolveRefRoute({ splat: 'N-4' }, registry, OFF).kind).toBe('resolve');
  });
});
