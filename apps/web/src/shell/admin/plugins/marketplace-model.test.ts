import { describe, expect, it } from 'vitest';
import {
  dependencyLine,
  firstChoice,
  offerOf,
  permissionLists,
  permissionSections,
  readsInBackground,
  signatureLine,
  sourceLine,
  trustKind,
  versionOptionLabel,
  versionTagLabel,
} from './marketplace-model';
import type { InstallPlan, MarketplacePlugin, MarketplaceVersion } from './marketplaces-api';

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
  it('adds the ref', () => {
    expect(sourceLine({ url: 'https://git.example/m', ref_name: 'main' })).toBe(
      'https://git.example/m @ main',
    );
    expect(sourceLine({ url: 'https://git.example/m', ref_name: null })).toBe(
      'https://git.example/m',
    );
  });
});

describe('versions', () => {
  it('labels withdrawn, incompatible and latest versions', () => {
    const ok = { version: '1.1.0', yanked: false, compatible: true };
    expect(versionOptionLabel(ok, '1.1.0')).toBe('1.1.0 (latest)');
    expect(versionOptionLabel({ ...ok, yanked: true }, null)).toBe('1.1.0 (withdrawn)');
    expect(versionOptionLabel({ ...ok, compatible: false }, null)).toBe('1.1.0 (incompatible)');
    expect(versionTagLabel({ ...ok, yanked: true })).toBe('1.1.0 · withdrawn');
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

describe('offerOf', () => {
  const release = (version: string, over: Partial<MarketplaceVersion> = {}) => ({
    version,
    commit: 'a'.repeat(40),
    sha256: 'b'.repeat(64),
    yanked: false,
    compatible: true,
    ...over,
  });
  const offered = (over: Partial<MarketplacePlugin>): MarketplacePlugin => ({
    id: 'acme.theme',
    name: 'Theme',
    repository: 'https://git.example/theme',
    subdir: '',
    kind: 'skin',
    tier: 'content',
    license: 'MIT',
    prefixes: [],
    versions: [release('1.1.0'), release('1.0.0')],
    latest_version: '1.1.0',
    ...over,
  });

  it('follows what the server says about the installed plugin', () => {
    expect(offerOf(offered({}))).toEqual({ kind: 'install' });
    expect(offerOf(offered({ installed_version: '1.0.0', update: '1.1.0' }))).toEqual({
      kind: 'update',
      version: '1.1.0',
    });
    expect(offerOf(offered({ installed_version: '1.1.0' }))).toEqual({ kind: 'current' });
    expect(offerOf(offered({ taken_by: 'first-party' }))).toEqual({
      kind: 'taken',
      by: 'first-party',
    });
  });

  it('never offers an older version, or one that cannot run here', () => {
    // 1.2.0 was withdrawn and is installed; the newest that is left is 1.1.0.
    expect(offerOf(offered({ installed_version: '1.2.0' }))).toEqual({ kind: 'none' });
    const none = { latest_version: null, versions: [release('9.0.0', { compatible: false })] };
    expect(offerOf(offered(none))).toEqual({ kind: 'none' });
  });

  it('asks for a choice when there are only test versions', () => {
    const p = offered({
      latest_version: null,
      versions: [release('1.0.0-rc.3', { yanked: true }), release('1.0.0-rc.2')],
    });
    expect(offerOf(p)).toEqual({ kind: 'choose' });
    expect(firstChoice(p)).toBeNull();
    expect(firstChoice(offered({}))).toBe('1.1.0');
  });

  it('lets somebody go from one test version to the next, and never picks it', () => {
    const p = offered({
      latest_version: null,
      versions: [release('1.0.0-rc.2'), release('1.0.0-rc.1')],
      installed_version: '1.0.0-rc.1',
    });
    expect(offerOf(p)).toEqual({ kind: 'choose' });
    expect(firstChoice(p)).toBeNull();
    expect(offerOf({ ...p, installed_version: '1.0.0-rc.2' })).toEqual({ kind: 'current' });
    // The publisher took the installed version out of the list.
    expect(offerOf({ ...p, installed_version: '1.0.0-beta.1' })).toEqual({ kind: 'choose' });
    // The release after it is an update like any other.
    const out = offered({
      latest_version: '1.0.0',
      update: '1.0.0',
      versions: [release('1.0.0'), ...p.versions],
      installed_version: '1.0.0-rc.1',
    });
    expect(offerOf(out)).toEqual({ kind: 'update', version: '1.0.0' });
    expect(firstChoice(out)).toBe('1.0.0');
  });

  it('offers test versions only to those who have one', () => {
    const versions = [release('1.1.0-rc.2'), release('1.1.0-rc.1'), release('1.0.0')];
    const p = offered({ latest_version: '1.0.0', versions });
    expect(offerOf({ ...p, installed_version: '1.0.0' })).toEqual({ kind: 'current' });
    const testing = { ...p, installed_version: '1.1.0-rc.1' };
    expect(offerOf(testing)).toEqual({ kind: 'choose' });
    // Not the release before it either.
    expect(firstChoice(testing)).toBeNull();
  });
});
