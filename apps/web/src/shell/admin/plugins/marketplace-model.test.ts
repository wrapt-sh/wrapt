import { describe, expect, it } from 'vitest';
import {
  dependencyLine,
  permissionLists,
  permissionSections,
  readsInBackground,
  signatureLine,
  sourceLine,
  trustKind,
  versionOptionLabel,
  versionTagLabel,
} from './marketplace-model';
import type { InstallPlan } from './marketplaces-api';

const plan = (over: Partial<InstallPlan> = {}): InstallPlan => ({
  marketplace: 'acme-plugins',
  plugin_id: 'acme.sales-digest',
  name: 'Sales digest pack',
  version: '1.1.0',
  commit: 'a'.repeat(40),
  sha256: 'b'.repeat(64),
  tier: 'content',
  kind: 'skill-pack',
  signature: { marketplace_signed: true, tag: 'v1.1.0', tag_signature_verified: true },
  permissions: { scopes: ['crm:read', 'notes:write'], egress: [] },
  dependencies: [],
  widened: false,
  requires_approval: true,
  plan_digest: 'c'.repeat(64),
  outcome: 'installable',
  build_steps: [],
  ...over,
});

describe('trustKind', () => {
  it('maps the trust column to the four chips, a local source winning', () => {
    expect(trustKind({ trust: 'first-party', local: false })).toBe('official');
    expect(trustKind({ trust: 'verified', local: false })).toBe('signed');
    expect(trustKind({ trust: 'unverified', local: false })).toBe('unsigned');
    expect(trustKind({ trust: 'unverified', local: true })).toBe('local');
  });
});

describe('sourceLine', () => {
  it('adds the ref, and names the built-in marketplace', () => {
    expect(sourceLine({ url: 'https://git.example/m', ref_name: 'main', trust: 'verified' })).toBe(
      'https://git.example/m @ main',
    );
    expect(sourceLine({ url: 'https://git.example/m', ref_name: null, trust: 'unverified' })).toBe(
      'https://git.example/m',
    );
    expect(sourceLine({ url: 'x', ref_name: null, trust: 'first-party' })).toBe(
      'Built into this Wrapt build',
    );
  });
});

describe('versions', () => {
  it('labels yanked, incompatible and latest versions', () => {
    const ok = { version: '1.1.0', yanked: false, compatible: true };
    expect(versionOptionLabel(ok, '1.1.0')).toBe('1.1.0 (latest)');
    expect(versionOptionLabel({ ...ok, yanked: true }, null)).toBe('1.1.0 (yanked)');
    expect(versionOptionLabel({ ...ok, compatible: false }, null)).toBe('1.1.0 (incompatible)');
    expect(versionTagLabel({ ...ok, yanked: true })).toBe('1.1.0 · yanked');
    expect(versionTagLabel({ ...ok, compatible: false })).toBe('1.1.0 · incompatible');
    expect(versionTagLabel(ok)).toBe('1.1.0');
  });
});

describe('readsInBackground', () => {
  it('is said about programs with scopes only', () => {
    const permissions = { scopes: ['notes:read'] };
    expect(readsInBackground(plan({ tier: 'process', permissions }))).toContain('only one person');
    expect(readsInBackground(plan({ tier: 'process', permissions: { scopes: [] } }))).toBeNull();
    expect(readsInBackground(plan({ tier: 'service', permissions }))).toBeNull();
  });
});

describe('permissionSections', () => {
  it('always lists the ten lists of the review, in order, empty ones as no rows', () => {
    const sections = permissionSections(plan());
    expect(sections.map((s) => s.key)).toEqual([
      'scopes',
      'data_classes',
      'toolsets',
      'egress',
      'secrets',
      'events_publish',
      'events_consume',
      'mcp_tools',
      'jobs',
      'settings',
    ]);
    expect(sections[0]?.rows.map((r) => r.text)).toEqual(['crm:read', 'notes:write']);
    expect(sections[3]?.rows).toEqual([]);
  });

  it('marks added entries widened and lists removed ones after the current ones', () => {
    const sections = permissionSections(
      plan({
        widened: true,
        permission_diff: {
          lists: {
            scopes: { added: ['notes:write'], removed: ['threads:run'] },
            egress: { added: [], removed: ['api.mailer.example'] },
          },
        },
      }),
    );
    expect(sections[0]?.rows).toEqual([
      { text: 'crm:read', kind: 'same' },
      { text: 'notes:write', kind: 'added' },
      { text: 'threads:run', kind: 'removed' },
    ]);
    expect(sections[3]?.rows).toEqual([{ text: 'api.mailer.example', kind: 'removed' }]);
  });

  it('shows the two additive lists only when they hold something', () => {
    const none = permissionSections(
      plan({ permissions: { search_providers: [], review_handlers: [] } }),
    );
    expect(none.some((s) => s.key === 'search_providers')).toBe(false);
    const some = permissionSections(plan({ permissions: { search_providers: ['notes-search'] } }));
    expect(some.find((s) => s.key === 'search_providers')?.label).toBe('Search providers');
  });

  it('drops anything that is not a list of strings', () => {
    expect(permissionLists({ scopes: ['a', 3, null], bad: 'x' })).toEqual({ scopes: ['a'] });
    expect(permissionLists(null)).toEqual({});
  });
});

describe('signatureLine and dependencyLine', () => {
  it('says how the version is vouched for', () => {
    expect(signatureLine(plan())).toEqual({
      ok: true,
      text: 'Marketplace signed, tag v1.1.0 verified',
    });
    expect(
      signatureLine(
        plan({
          signature: { marketplace_signed: false, tag: null, tag_signature_verified: false },
        }),
      ),
    ).toEqual({ ok: false, text: 'Unsigned: pinned by commit and hash only' });
    expect(
      signatureLine(
        plan({ signature: { marketplace_signed: true, tag: null, tag_signature_verified: false } }),
      ).text,
    ).toBe('Marketplace signed; this version is pinned without a tag');
  });

  it('names what is wrong with a dependency', () => {
    const d = {
      id: 'ledger',
      name: 'Ledger',
      required: '>=0.1.0',
      installed: '0.1.0',
      satisfied: true,
    };
    expect(dependencyLine(d)).toBe('Satisfied (0.1.0)');
    expect(dependencyLine({ ...d, installed: null, satisfied: false })).toBe('Missing');
    expect(dependencyLine({ ...d, installed: '0.0.9', satisfied: false })).toBe(
      'Too old or switched off (0.0.9)',
    );
  });
});
