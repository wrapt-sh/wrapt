import { describe, expect, it } from 'vitest';
import {
  canEnableTogether,
  enabledDependents,
  missingRequirements,
  requiredBy,
  restoreCandidates,
  restoreRows,
  restoreSelection,
  usesWhenInstalled,
} from './chain';
import { actionsFor, type PluginRow } from './model';

function plugin(id: string, over: Partial<PluginRow> = {}): PluginRow {
  return {
    id,
    name: id.charAt(0).toUpperCase() + id.slice(1),
    version: '0.1.0',
    tier: 'native',
    kind: 'module',
    state: 'enabled',
    removable: false,
    core: false,
    requires: [],
    marketplace: 'first-party',
    updated_at: '2026-11-20T10:00:00Z',
    ...over,
  };
}

// directory <- crm <- campaigns; directory <- web; web <- product (needs web and directory);
// analytics and mail use directory only when it is installed.
const directory = plugin('directory', { foundation: true, removable: true });
const crm = plugin('crm', { requires: ['directory'] });
const campaigns = plugin('campaigns', { requires: ['crm'] });
const web = plugin('web', { requires: ['directory'] });
const product = plugin('product', { requires: ['web'], state: 'disabled' });
const analytics = plugin('analytics', { optional: ['directory'] });
const mail = plugin('mail', { optional: ['directory'], state: 'disabled' });
const loops = plugin('loops', { core: true });
const all = [directory, crm, campaigns, web, product, analytics, mail, loops];

describe('requiredBy', () => {
  it('lists every plugin that needs it, directly or through another, requirements first', () => {
    expect(requiredBy(directory, all).map((p) => p.id)).toEqual([
      'crm',
      'web',
      'campaigns',
      'product',
    ]);
  });

  it('is empty for a plugin nobody needs, and does not loop on a cycle', () => {
    expect(requiredBy(loops, all)).toEqual([]);
    const a = plugin('a', { requires: ['b'] });
    const b = plugin('b', { requires: ['a'] });
    expect(requiredBy(a, [a, b]).map((p) => p.id)).toEqual(['b']);
  });
});

describe('usesWhenInstalled', () => {
  it('lists the plugins that name it as optional', () => {
    expect(usesWhenInstalled(directory, all).map((p) => p.id)).toEqual(['analytics', 'mail']);
    expect(usesWhenInstalled(crm, all)).toEqual([]);
  });
});

describe('enabledDependents', () => {
  it('is the enabled part of the closure, which is what the request carries', () => {
    expect(enabledDependents(directory, all).map((p) => p.id)).toEqual(['crm', 'web', 'campaigns']);
  });
});

describe('missingRequirements', () => {
  it('lists the not-enabled plugins of the transitive requirements, requirements first', () => {
    const off = [
      plugin('directory', { state: 'disabled', foundation: true }),
      plugin('crm', { requires: ['directory'], state: 'disabled' }),
      plugin('campaigns', { requires: ['crm'], state: 'disabled' }),
    ];
    expect(missingRequirements(off[2] as PluginRow, off).missing.map((p) => p.id)).toEqual([
      'directory',
      'crm',
    ]);
  });

  it('skips an enabled requirement and keeps what it needs out of the list only when enabled', () => {
    expect(missingRequirements(product, all).missing).toEqual([]);
    expect(missingRequirements(directory, all).missing).toEqual([]);
  });

  it('reports a requirement the list does not hold', () => {
    const lonely = plugin('lonely', { requires: ['ghost'] });
    expect(missingRequirements(lonely, [lonely])).toEqual({ missing: [], unknown: ['ghost'] });
  });
});

describe('canEnableTogether', () => {
  it('allows disabled requirements, and a removed foundation', () => {
    const dir = plugin('directory', { state: 'maintenance', foundation: true });
    const c = plugin('crm', { requires: ['directory'], state: 'disabled' });
    expect(canEnableTogether(c, [dir, c])).toEqual({ ok: true, blockers: [] });
  });

  it('names the requirements that cannot come on: purged, removed non-foundations, unknown', () => {
    const ledger = plugin('ledger', { state: 'maintenance' });
    const forms = plugin('forms', { requires: ['ledger'], state: 'disabled' });
    expect(canEnableTogether(forms, [ledger, forms])).toEqual({ ok: false, blockers: ['ledger'] });
    const gone = plugin('gone', { state: 'purged' });
    const user = plugin('user', { requires: ['gone', 'ghost'], state: 'disabled' });
    expect(canEnableTogether(user, [gone, user])).toEqual({
      ok: false,
      blockers: ['gone', 'ghost'],
    });
  });
});

describe('restoreCandidates', () => {
  it('lists the plugins switched off with the foundation, each with what else is off', () => {
    const dir = plugin('directory', { state: 'disabled', foundation: true });
    const c = plugin('crm', {
      requires: ['directory'],
      state: 'disabled',
      cascade_from: 'directory',
    });
    const w = plugin('web', {
      requires: ['directory', 'analytics'],
      state: 'disabled',
      cascade_from: 'directory',
    });
    const an = plugin('analytics', { state: 'disabled' });
    const other = plugin('other', { state: 'disabled', cascade_from: 'someone' });
    const got = restoreCandidates(dir, [dir, c, w, an, other]);
    expect(got.map((x) => [x.plugin.id, x.blockedBy.map((b) => b.id)])).toEqual([
      ['crm', []],
      ['web', ['analytics']],
    ]);
  });

  it('does not count another candidate as blocking, and leaves out the ones already on', () => {
    const dir = plugin('directory', { state: 'disabled', foundation: true });
    const w = plugin('web', {
      requires: ['directory'],
      state: 'disabled',
      cascade_from: 'directory',
    });
    const p = plugin('product', {
      requires: ['web', 'directory'],
      state: 'disabled',
      cascade_from: 'directory',
    });
    const on = plugin('crm', { requires: ['directory'], cascade_from: 'directory' });
    const got = restoreCandidates(dir, [dir, w, p, on]);
    expect(got.map((x) => [x.plugin.id, x.blockedBy.length])).toEqual([
      ['web', 0],
      ['product', 0],
    ]);
  });
});

describe('restoreSelection', () => {
  const dir = plugin('directory', { state: 'disabled', foundation: true });
  const w = plugin('web', {
    requires: ['directory'],
    state: 'disabled',
    cascade_from: 'directory',
  });
  const p = plugin('product', {
    requires: ['web', 'directory'],
    state: 'disabled',
    cascade_from: 'directory',
  });
  const c = plugin('crm', {
    requires: ['directory'],
    state: 'disabled',
    cascade_from: 'directory',
  });
  const candidates = restoreCandidates(dir, [dir, w, p, c]);

  it('sends the ticked ones', () => {
    expect(restoreSelection(candidates, new Set(['web', 'product', 'crm']))).toEqual([
      'web',
      'product',
      'crm',
    ]);
  });

  it('drops a plugin whose requirement among the candidates is not ticked', () => {
    expect(restoreSelection(candidates, new Set(['product', 'crm']))).toEqual(['crm']);
  });

  it('never sends a blocked one', () => {
    const an = plugin('analytics', { state: 'disabled' });
    const b = plugin('blocked', {
      requires: ['directory', 'analytics'],
      state: 'disabled',
      cascade_from: 'directory',
    });
    const list = restoreCandidates(dir, [dir, b, an]);
    expect(restoreSelection(list, new Set(['blocked']))).toEqual([]);
  });
});

describe('restoreRows', () => {
  const dir = plugin('directory', { state: 'disabled', foundation: true });
  const a = plugin('crm', {
    requires: ['directory'],
    state: 'disabled',
    cascade_from: 'directory',
  });
  const b = plugin('campaigns', {
    requires: ['directory', 'crm'],
    state: 'disabled',
    cascade_from: 'directory',
  });

  it('shows a plugin unticked and locked when the one it needs is unticked', () => {
    const { chosen, rows } = restoreRows(
      restoreCandidates(dir, [dir, a, b]),
      new Set(['campaigns']),
    );
    expect(chosen).toEqual([]);
    expect(rows.map((r) => [r.plugin.id, r.checked])).toEqual([
      ['crm', false],
      ['campaigns', false],
    ]);
    expect(rows[1]?.needs.map((n) => n.id)).toEqual(['crm']);
    expect(rows[0]?.needs).toEqual([]);
  });

  it('locks the chain when the first plugin is blocked by one that is off', () => {
    const an = plugin('analytics', { state: 'disabled' });
    const blocked = plugin('crm', {
      requires: ['directory', 'analytics'],
      state: 'disabled',
      cascade_from: 'directory',
    });
    const { chosen, rows } = restoreRows(
      restoreCandidates(dir, [dir, blocked, b, an]),
      new Set(['crm', 'campaigns']),
    );
    expect(chosen).toEqual([]);
    expect(rows.map((r) => r.checked)).toEqual([false, false]);
    expect(rows[0]?.needs.map((n) => n.name)).toEqual(['Analytics']);
    expect(rows[1]?.needs.map((n) => n.name)).toEqual(['Crm']);
  });

  it('checks everything and needs nothing when everything is ticked', () => {
    const { chosen, rows } = restoreRows(
      restoreCandidates(dir, [dir, a, b]),
      new Set(['crm', 'campaigns']),
    );
    expect(chosen).toEqual(['crm', 'campaigns']);
    expect(rows.map((r) => r.checked)).toEqual([true, true]);
    expect(rows.map((r) => r.needs)).toEqual([[], []]);
  });
});

describe('actionsFor a foundation', () => {
  it('offers Disable and Remove although enabled plugins need it (the chain dialog asks)', () => {
    const a = actionsFor(directory, all);
    expect(a.disable).toEqual({ offered: true, enabled: true });
    expect(a.remove).toEqual({ offered: true, enabled: true });
  });

  it('keeps Disable off for a plain plugin with enabled dependents', () => {
    const a = actionsFor(crm, all);
    expect(a.disable.enabled).toBe(false);
    expect(a.disable.reason).toBe('Required by Campaigns');
  });

  it('offers Enable when everything it needs can be switched on with it', () => {
    const dir = plugin('directory', { state: 'disabled', foundation: true });
    const c = plugin('crm', { requires: ['directory'], state: 'disabled' });
    expect(actionsFor(c, [dir, c]).enable).toEqual({ offered: true, enabled: true });
  });

  it('keeps Enable off when a requirement cannot be switched on', () => {
    const ledger = plugin('ledger', { state: 'maintenance' });
    const forms = plugin('forms', { requires: ['ledger'], state: 'disabled' });
    expect(actionsFor(forms, [ledger, forms]).enable).toEqual({
      offered: true,
      enabled: false,
      reason: 'Needs Ledger enabled first',
    });
  });
});
