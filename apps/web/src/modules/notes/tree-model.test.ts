import { describe, expect, it } from 'vitest';
import {
  ancestorKeys,
  buildRows,
  childrenByParent,
  isHeading,
  onlyMine,
  revealPath,
  SHARED_ID,
  sharedNodes,
  showsPages,
  sortSpaces,
  spacePath,
  spaceRowId,
  subtreeKeys,
  TEAMSPACES_ID,
  type SharedPages,
  type SpacePages,
} from './tree-model';
import type { SharedNode, Space, SpaceKind, TreeNode } from './types';

const space = (id: string, kind: SpaceKind, name = id): Space =>
  ({ id, kind, name, ref: `notes_space:${id}`, my_role: 'editor' }) as Space;
const node = (key: string, parent: string | null, rank: string, title = key): TreeNode => ({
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
/** A page of the Shared section: somebody else's unless `mine`, shared at `at` when at the top. */
const sharedNode = (key: string, fields: Partial<SharedNode> = {}): SharedNode => ({
  id: `id-${key}`,
  key,
  title: key,
  icon: null,
  parent: null,
  rank: 'a',
  child_count: 0,
  space_id: 'theirs',
  role: 'viewer',
  mine: false,
  share: null,
  ...fields,
});
const sharedAt = (at: string): SharedNode['share'] => ({ by: 'u-tom', at, people: 1 });
const nothing: SharedPages = { state: 'ready', nodes: [] };

describe('the tree model (WK2b D4)', () => {
  it('puts workspace spaces first, restricted next and the private space last', () => {
    const ordered = sortSpaces([
      space('priv', 'private'),
      space('lead', 'restricted'),
      space('prod', 'workspace'),
      space('eng', 'workspace'),
    ]);
    expect(ordered.map((s) => s.id)).toEqual(['prod', 'eng', 'lead', 'priv']);
  });

  it('nests pages by parent in rank order, whatever order the server sent', () => {
    const nodes = [node('N-3', 'N-1', 'b'), node('N-2', 'N-1', 'a'), node('N-1', null, 'a')];
    const pages = new Map<string, SpacePages>([['s', { state: 'ready', nodes }]]);
    const rows = buildRows({
      spaces: [space('s', 'workspace')],
      pages,
      shared: nothing,
      expansion: new Map([['N-1', true]]),
    });
    expect(rows.map((r) => r.id)).toEqual([
      ...[TEAMSPACES_ID, spaceRowId('s'), 'N-1', 'N-2', 'N-3'],
      ...[SHARED_ID, 'status:shared'],
    ]);
    expect(rows.map((r) => r.level)).toEqual([1, 2, 3, 4, 4, 1, 2]);
  });

  it('computes setsize and posinset from the data, among siblings', () => {
    const nodes = [node('N-1', null, 'a'), node('N-2', null, 'b'), node('N-3', null, 'c')];
    const rows = buildRows({
      spaces: [space('s', 'workspace')],
      pages: new Map([['s', { state: 'ready', nodes }]]),
      shared: nothing,
      expansion: new Map(),
    });
    const pagesOnly = rows.filter((r) => r.kind === 'page');
    expect(pagesOnly.map((r) => [r.posInSet, r.setSize])).toEqual([
      [1, 3],
      [2, 3],
      [3, 3],
    ]);
    expect(pagesOnly[1]).toMatchObject({ prevKey: 'N-1', nextKey: 'N-3' });
    expect(pagesOnly[0]).toMatchObject({ prevKey: null });
    expect(pagesOnly[2]).toMatchObject({ nextKey: null });
  });

  it('shows the children of expanded pages only; collapsed is the default', () => {
    const nodes = [node('N-1', null, 'a'), node('N-2', 'N-1', 'a')];
    const input = {
      spaces: [space('s', 'workspace')],
      pages: new Map<string, SpacePages>([['s', { state: 'ready', nodes }]]),
      shared: nothing,
    };
    const collapsed = buildRows({ ...input, expansion: new Map([[SHARED_ID, false]]) });
    expect(collapsed.map((r) => r.id)).toEqual([TEAMSPACES_ID, spaceRowId('s'), 'N-1', SHARED_ID]);
    expect(collapsed[2]).toMatchObject({ expandable: true, expanded: false });
    const open = buildRows({ ...input, expansion: new Map([['N-1', true]]) });
    expect(open.map((r) => r.id).slice(0, 4)).toEqual([
      TEAMSPACES_ID,
      spaceRowId('s'),
      'N-1',
      'N-2',
    ]);
  });

  it('collapses a space, hiding its pages', () => {
    const nodes = [node('N-1', null, 'a')];
    const rows = buildRows({
      spaces: [space('s', 'workspace')],
      pages: new Map([['s', { state: 'ready', nodes }]]),
      shared: nothing,
      expansion: new Map([[spaceRowId('s'), false]]),
    });
    expect(rows.map((r) => r.id).slice(0, 3)).toEqual([TEAMSPACES_ID, spaceRowId('s'), SHARED_ID]);
    expect(rows[1]).toMatchObject({ expanded: false });
  });

  it('puts the teamspaces in their section and the private space beside it, as a section', () => {
    const rows = buildRows({
      spaces: [space('priv', 'private'), space('lead', 'restricted'), space('prod', 'workspace')],
      pages: new Map<string, SpacePages>([
        ['priv', { state: 'ready', nodes: [node('N-9', null, 'a')] }],
        ['lead', { state: 'ready', nodes: [node('N-5', null, 'a')] }],
        ['prod', { state: 'ready', nodes: [node('N-1', null, 'a')] }],
      ]),
      shared: nothing,
      expansion: new Map(),
    });
    const [own, lead, prod] = ['priv', 'lead', 'prod'].map(spaceRowId);
    expect(rows.map((r) => [r.id, r.level, r.posInSet, r.setSize, r.parentId])).toEqual([
      [TEAMSPACES_ID, 1, 1, 3, null],
      [prod, 2, 1, 2, TEAMSPACES_ID],
      ['N-1', 3, 1, 1, prod],
      [lead, 2, 2, 2, TEAMSPACES_ID],
      ['N-5', 3, 1, 1, lead],
      [SHARED_ID, 1, 2, 3, null],
      ['status:shared', 2, 1, 1, SHARED_ID],
      [own, 1, 3, 3, null],
      ['N-9', 2, 1, 1, own],
    ]);
    expect(rows.filter(isHeading).map((r) => r.id)).toEqual([TEAMSPACES_ID, SHARED_ID, own]);
  });

  it('closes the Teamspaces section without closing Private', () => {
    const spaces = [space('prod', 'workspace'), space('priv', 'private')];
    const expansion = new Map([[TEAMSPACES_ID, false]]);
    const pages = new Map<string, SpacePages>([['priv', { state: 'ready', nodes: [] }]]);
    const rows = buildRows({ spaces, pages, shared: nothing, expansion });
    expect(rows.map((r) => r.id)).toEqual([
      ...[TEAMSPACES_ID, SHARED_ID, 'status:shared'],
      ...[spaceRowId('priv'), 'status:priv'],
    ]);
    expect(rows[0]).toMatchObject({ expanded: false });
    // What is not shown is not fetched; opening a page opens the section and the space.
    expect(spaces.map((s) => showsPages(s, expansion))).toEqual([false, true]);
    expect(spaces.map(spacePath)).toEqual([
      [TEAMSPACES_ID, spaceRowId('prod')],
      [spaceRowId('priv')],
    ]);
  });

  it('says "No teamspaces" beside a private space, and shows no section to who sees no space', () => {
    const only = buildRows({
      spaces: [space('priv', 'private')],
      pages: new Map([['priv', { state: 'ready', nodes: [] }]]),
      shared: nothing,
      expansion: new Map(),
    });
    expect(only.map((r) => (r.kind === 'status' ? r.text : r.id))).toEqual([
      TEAMSPACES_ID,
      'No teamspaces',
      SHARED_ID,
      'No shared pages',
      spaceRowId('priv'),
      'No pages',
    ]);
    const none = { spaces: [], pages: new Map<string, SpacePages>(), expansion: new Map() };
    expect(buildRows({ ...none, shared: nothing })).toEqual([]);
    expect(buildRows({ ...none, shared: { state: 'loading' } })).toEqual([]);
    // A page somebody shared with her is there all the same.
    const given = buildRows({ ...none, shared: { state: 'ready', nodes: [sharedNode('N-7')] } });
    expect(given.map((r) => [r.id, r.level, r.posInSet, r.setSize])).toEqual([
      [SHARED_ID, 1, 1, 1],
      ['N-7', 2, 1, 1],
    ]);
  });

  it('says "No pages" for an empty space and shows loading and failure lines', () => {
    const rows = buildRows({
      spaces: [space('a', 'workspace'), space('b', 'workspace'), space('c', 'workspace')],
      pages: new Map<string, SpacePages>([
        ['a', { state: 'ready', nodes: [] }],
        ['c', { state: 'error' }],
      ]),
      shared: { state: 'error' },
      expansion: new Map(),
    });
    const status = rows.filter((r) => r.kind === 'status').map((r) => r.text);
    expect(status).toEqual([
      'No pages',
      'Loading pages…',
      'Could not load the pages',
      'Could not load the pages',
    ]);
  });

  it('lists a page whose parent is missing at the top of its space', () => {
    const grouped = childrenByParent([node('N-5', 'N-99', 'a')]);
    expect(grouped.get('')?.map((n) => n.key)).toEqual(['N-5']);
  });

  it('finds the ancestors of a page, nearest last', () => {
    const nodes = [node('N-1', null, 'a'), node('N-2', 'N-1', 'a'), node('N-3', 'N-2', 'a')];
    expect(ancestorKeys(nodes, 'N-3')).toEqual(['N-1', 'N-2']);
    expect(ancestorKeys(nodes, 'N-1')).toEqual([]);
    expect(ancestorKeys(nodes, 'N-404')).toEqual([]);
  });

  it('collects a page and all its descendants', () => {
    const nodes = [
      node('N-1', null, 'a'),
      node('N-2', 'N-1', 'a'),
      node('N-3', 'N-2', 'a'),
      node('N-4', null, 'b'),
    ];
    expect([...subtreeKeys(nodes, 'N-1')].sort()).toEqual(['N-1', 'N-2', 'N-3']);
  });
});

describe('the Shared section (NTS-FR-91)', () => {
  const spaces = [space('prod', 'workspace'), space('priv', 'private')];
  const mine = { mine: true, role: 'admin', space_id: 'priv' } as const;
  const given: SharedPages = {
    state: 'ready',
    nodes: [
      sharedNode('N-41', { rank: 'a', share: sharedAt('2026-12-01T09:00:00Z') }),
      sharedNode('N-43', { rank: 'b', parent: 'N-42' }),
      sharedNode('N-44', { rank: 'a', parent: 'N-42' }),
      sharedNode('N-42', { ...mine, rank: 'c', share: sharedAt('2026-12-03T09:00:00Z') }),
    ],
  };

  it('puts the page shared last first, and its sub-pages in their own order', () => {
    const rows = buildRows({
      spaces,
      pages: new Map(),
      shared: given,
      expansion: new Map([['N-42', true]]),
    }).filter((r) => r.kind === 'page');
    expect(rows.map((r) => [r.id, r.level, r.parentId])).toEqual([
      ['N-42', 2, SHARED_ID],
      ['N-44', 3, 'N-42'],
      ['N-43', 3, 'N-42'],
      ['N-41', 2, SHARED_ID],
    ]);
    // Where a page came from decides its order at the top, so nobody moves it up or down there.
    expect(rows.map((r) => [r.prevKey, r.nextKey])).toEqual([
      [null, null],
      [null, 'N-43'],
      ['N-44', null],
      [null, null],
    ]);
    // A new sub-page goes into the page's own space.
    expect(rows.map((r) => r.spaceId)).toEqual(['priv', 'theirs', 'theirs', 'theirs']);
  });

  it('leaves Private what only its owner can open', () => {
    const nodes = [
      { ...node('N-42', null, 'a'), shared: true },
      node('N-44', 'N-42', 'a'),
      node('N-50', null, 'b'),
      { ...node('N-52', 'N-50', 'a'), shared: true },
    ];
    expect(onlyMine(nodes).map((n) => n.key)).toEqual(['N-50']);
    // The two lists are read separately: what Shared holds already is not in Private as well.
    expect(onlyMine([node('N-42', null, 'a')], [{ key: 'N-42' }])).toEqual([]);
    const pages = new Map<string, SpacePages>([['priv', { state: 'ready', nodes }]]);
    const rows = buildRows({ spaces, pages, shared: given, expansion: new Map() });
    const ids = rows.map((r) => r.id);
    expect(new Set(ids).size).toBe(ids.length);
    expect(ids.slice(-2)).toEqual([spaceRowId('priv'), 'N-50']);
  });

  it("leaves a page to its teamspace's tree once the person is in the teamspace", () => {
    const joined = [...spaces, space('theirs', 'restricted')];
    expect(sharedNodes(given, joined).map((n) => n.key)).toEqual(['N-42']);
  });

  it('opens what leads to a page, in Shared or in its space', () => {
    const nodes = [{ ...node('N-42', null, 'a'), shared: true }, node('N-51', 'N-50', 'a')];
    const pages = new Map<string, SpacePages>([
      ['priv', { state: 'ready', nodes: [...nodes, node('N-50', null, 'b')] }],
    ]);
    const lists = { spaces, pages, shared: given };
    expect(revealPath(lists, 'N-44')).toEqual([SHARED_ID, 'N-42']);
    expect(revealPath(lists, 'N-51')).toEqual([spaceRowId('priv'), 'N-50']);
    expect(revealPath(lists, 'N-99')).toBeNull();
    // Its own tree says that the page is shared before the Shared list is there.
    expect(revealPath({ ...lists, shared: { state: 'loading' } }, 'N-42')).toBeNull();
  });
});
