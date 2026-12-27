import { describe, expect, it } from 'vitest';
import type { BootstrapProject } from '../projects/store';
import type { ModuleManifest, ModuleSetupSpec } from '../sdk/manifest';
import { mayComplete, pendingSetupOf, type PendingSetupInput } from './pending';

const spec = (asks: ModuleSetupSpec['asks']): ModuleSetupSpec => ({ asks, Setup: () => null });

const manifest: ModuleManifest = {
  id: 'crm',
  label: 'CRM',
  icon: 'crm',
  basePath: '/crm',
  nav: { placement: 'top', order: 1 },
  tabs: [
    { id: 'pipeline', label: 'Pipeline', to: '/crm', order: 1 },
    { id: 'companies', label: 'Companies', to: '/crm/companies', order: 2 },
  ],
  setup: spec('project_admin'),
};

const project = (over: Partial<BootstrapProject> = {}): BootstrapProject => ({
  id: 'p1',
  slug: 'default',
  name: 'Default',
  currency: 'USD',
  role: 'admin',
  modules: [{ id: 'crm', enabled: true }],
  ...over,
});

const pending = (over: Partial<PendingSetupInput> = {}) =>
  pendingSetupOf({
    manifest,
    project: project(),
    role: 'member',
    pathname: '/crm',
    search: {},
    passed: false,
    ...over,
  });

describe('who may complete a setup', () => {
  it.each([
    ['project_admin', 'admin', 'member', true],
    ['project_admin', 'member', 'admin', true],
    ['project_admin', 'member', 'member', false],
    ['workspace_admin', 'admin', 'member', true],
    ['workspace_admin', 'member', 'admin', false],
  ] as const)('%s, workspace %s, project %s: %s', (asks, role, projectRole, allowed) => {
    expect(mayComplete(spec(asks), role, projectRole)).toBe(allowed);
  });
});

describe('when a setup is shown', () => {
  it.each(['/crm', '/crm/', '/crm/companies'])('on the page %s of the module', (pathname) => {
    expect(pending({ pathname })).toMatchObject({ again: false });
  });

  it.each([
    ['a link to one item', { pathname: '/crm/companies/C-1' }],
    ['an item in the drawer', { search: { peek: 'C-1' } }],
    ['a member of the project', { project: project({ role: 'member' }) }],
    ['a module without a setup', { manifest: { ...manifest, setup: undefined } }],
    ['a project nobody resolved', { project: undefined }],
    ['a module that is off', { project: project({ modules: [{ id: 'crm', enabled: false }] }) }],
    ['a module the server does not list', { project: project({ modules: [] }) }],
    ['a setup that just ended', { passed: true }],
    [
      'a finished one',
      { project: project({ modules: [{ id: 'crm', enabled: true, setup: 'done' }] }) },
    ],
    [
      'a skipped one',
      { project: project({ modules: [{ id: 'crm', enabled: true, setup: 'skipped' }] }) },
    ],
  ] as [string, Partial<PendingSetupInput>][])('not for %s', (_, over) => {
    expect(pending(over)).toBeNull();
  });

  it('opens again from the settings, for those who may complete it', () => {
    const done = project({ modules: [{ id: 'crm', enabled: true, setup: 'done' }] });
    const again = { project: done, search: { setup: 1 }, passed: true };
    expect(pending(again)).toMatchObject({ again: true });
    expect(pending({ ...again, project: { ...done, role: 'member' } })).toBeNull();
  });
});
