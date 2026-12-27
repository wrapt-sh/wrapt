import { describe, expect, it } from 'vitest';
import { librarySearchSchema, privateRows, sharedRows, teamspaceRows } from './library-model';
import type { SpacePages } from './tree-model';
import type { SharedNode, Space, SpaceKind, TreeNode } from './types';

const space = (id: string, kind: SpaceKind, name: string): Space =>
  ({ id, kind, name, ref: `notes_space:${id}`, my_role: 'editor' }) as Space;
const node = (key: string, parent: string | null, rank: string, title: string): TreeNode => ({
  id: `id-${key}`,
  key,
  title,
  icon: null,
  parent,
  rank,
  child_count: 0,
  shared: false,
  role: 'editor',
});

const teamspaces = [
  space('prod', 'workspace', 'Product'),
  space('eng', 'workspace', 'Engineering'),
  space('lead', 'restricted', 'Leadership'),
];
const handbook = [
  node('N-1', null, 'a', 'Product handbook'),
  node('N-2', 'N-1', 'a', 'Roadmap'),
  node('N-4', 'N-2', 'a', 'Pricing page copy'),
  node('N-6', null, 'b', 'Weekly sync'),
];
const pages = new Map<string, SpacePages>([
  ['prod', { state: 'ready', nodes: handbook }],
  ['eng', { state: 'ready', nodes: [] }],
]);
const none: ReadonlySet<string> = new Set<string>();
const brief = (rows: ReturnType<typeof teamspaceRows>) =>
  rows.map((row) => (row.kind === 'status' ? row.text : `${row.id}${row.open ? ' open' : ''}`));

describe('the Library as data (NTS-FR-07)', () => {
  it('lists the teamspaces closed, and opens each and its pages one by one', () => {
    expect(brief(teamspaceRows({ teamspaces, pages, open: none, q: '' }))).toEqual([
      'prod',
      'eng',
      'lead',
    ]);
    const open = new Set(['prod', 'N-1', 'eng', 'lead']);
    const rows = teamspaceRows({ teamspaces, pages, open, q: '' });
    expect(brief(rows)).toEqual([
      'prod open',
      'N-1 open',
      'N-2',
      'N-6',
      'eng open',
      'No pages',
      'lead open',
      'Loading pages…',
    ]);
    expect(rows.filter((r) => r.kind === 'page').map((r) => [r.level, r.expandable])).toEqual([
      [1, true],
      [2, true],
      [1, false],
    ]);
  });

  it('a search keeps the teamspaces that match or hold a match, with the path of each page', () => {
    const found = teamspaceRows({
      teamspaces,
      pages: new Map([...pages, ['lead', { state: 'ready', nodes: [] }]]),
      open: none,
      q: ' PRI ',
    });
    expect(brief(found)).toEqual(['prod open', 'N-4']);
    expect(found[1]).toMatchObject({ level: 1, path: 'Product handbook / Roadmap' });
    const byName = teamspaceRows({ teamspaces, pages, open: none, q: 'engin' });
    // Leadership has not loaded: it says so instead of looking as if nothing matched there.
    expect(brief(byName)).toEqual(['eng', 'lead open', 'Loading pages…']);
  });

  it('lists the private pages from the top level', () => {
    const rows = privateRows({ nodes: handbook, open: new Set(['N-1']), q: '' });
    expect(rows.map((r) => [r.id, r.level])).toEqual([
      ['N-1', 0],
      ['N-2', 1],
      ['N-6', 0],
    ]);
    const found = privateRows({ nodes: handbook, open: none, q: 'road' });
    expect(found).toMatchObject([{ id: 'N-2', level: 0, path: 'Product handbook' }]);
  });

  it('lists the shared pages, the one shared last first, with their sub-pages', () => {
    const shared = (
      key: string,
      title: string,
      parent: string | null,
      at?: string,
    ): SharedNode => ({
      ...{ id: key, key, title, icon: null, parent, rank: 'a', child_count: 0 },
      ...{ space_id: 's', role: 'viewer', mine: false },
      share: at === undefined ? null : { by: 'u-tom', at, people: 1 },
    });
    const nodes = [
      shared('N-18', 'Runner costs', null, '2026-12-01T09:00:00Z'),
      shared('N-19', 'Prices', 'N-18'),
      shared('N-21', 'Demo script', null, '2026-12-02T09:00:00Z'),
    ];
    const all = sharedRows({ nodes, open: new Set(['N-18']), q: '' });
    expect(all.map((r) => [r.id, r.level])).toEqual([
      ['N-21', 0],
      ['N-18', 0],
      ['N-19', 1],
    ]);
    const found = sharedRows({ nodes, open: none, q: 'pric' });
    expect(found).toMatchObject([{ id: 'N-19', level: 0, path: 'Runner costs' }]);
  });

  it('keeps the default tab and unknown ones out of the URL', () => {
    expect(librarySearchSchema.parse({ tab: 'recents' })).toEqual({ tab: 'recents' });
    expect(librarySearchSchema.parse({ tab: 'teamspaces' }).tab).toBeUndefined();
    expect(librarySearchSchema.parse({ tab: 'shared' })).toEqual({ tab: 'shared' });
    expect(librarySearchSchema.parse({ tab: 'trash' }).tab).toBeUndefined();
  });
});
