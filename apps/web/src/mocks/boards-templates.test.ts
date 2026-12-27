import { readAllItems } from '@wrapt/board-engine';
import { describe, expect, it } from 'vitest';
import { mockBoards, resetMockBoards } from './boards';
import { getBoardsCollabServer } from './boards-collab';
import { BUILTIN_TEMPLATE_DOCUMENTS } from './boards-templates';
import { mockServer, request } from './test-helpers';

interface TemplateDto {
  id: string;
  kind: string;
  title: string;
  category: string;
  item_count: number;
  preview: { shapes: { t: string }[] } | null;
}
interface BoardDto {
  key: string;
  item_count: number;
  source: { kind: string; ref?: string } | null;
}

mockServer(resetMockBoards);

let counter = 0;
const post = (path: string, body: unknown) =>
  request(path, 'POST', body, { 'Idempotency-Key': `tpl-${String((counter += 1))}` });

function countByType(id: string): Record<string, number> {
  const counts: Record<string, number> = {};
  for (const item of BUILTIN_TEMPLATE_DOCUMENTS[id]?.items ?? []) {
    counts[item.t] = (counts[item.t] ?? 0) + 1;
  }
  return counts;
}

describe('built-in template content (BD4 T7)', () => {
  // The numbers of crates/modules/boards/impl/templates/*.json.
  it('has the backend item counts per template', () => {
    expect(countByType('retro')).toEqual({ frame: 3, sticky: 9, text: 1 });
    expect(countByType('kanban')).toEqual({ frame: 4, card: 7 });
    expect(countByType('storymap')).toEqual({ frame: 2, sticky: 15, text: 1 });
    expect(countByType('flow')).toEqual({ shape: 6, connector: 5, text: 1 });
    expect(countByType('swot')).toEqual({ frame: 4, sticky: 16, text: 1 });
    expect(countByType('journey')).toEqual({ frame: 5, sticky: 15, connector: 4, text: 1 });
    expect(countByType('prioritisation')).toEqual({ frame: 4, sticky: 10, text: 5 });
    expect(countByType('sprint')).toEqual({ frame: 4, card: 10, text: 1 });
  });

  it('names the frames of the planning templates in d.title', () => {
    const names = (id: string): unknown[] =>
      (BUILTIN_TEMPLATE_DOCUMENTS[id]?.items ?? [])
        .filter((i) => i.t === 'frame')
        .map((i) => i.d['title']);
    expect(names('swot')).toEqual(['Strengths', 'Weaknesses', 'Opportunities', 'Threats']);
    expect(names('journey')).toEqual(['Discover', 'Sign up', 'First use', 'Get help', 'Renew']);
    expect(names('prioritisation')).toEqual(['Quick wins', 'Big bets', 'Fill-ins', 'Time sinks']);
    expect(names('sprint')).toEqual(['Backlog', 'Sprint', 'Doing', 'Done']);
  });

  it('attaches every flowchart connector to shapes of the template', () => {
    const items = BUILTIN_TEMPLATE_DOCUMENTS['flow']?.items ?? [];
    const shapes = new Set(items.filter((i) => i.t === 'shape').map((i) => i.id));
    for (const connector of items.filter((i) => i.t === 'connector')) {
      const ends = connector.c as { a: { i: string }; b: { i: string } };
      expect(shapes.has(ends.a.i)).toBe(true);
      expect(shapes.has(ends.b.i)).toBe(true);
    }
  });

  it('attaches every journey connector to stickies of the template', () => {
    const items = BUILTIN_TEMPLATE_DOCUMENTS['journey']?.items ?? [];
    const stickies = new Set(items.filter((i) => i.t === 'sticky').map((i) => i.id));
    const connectors = items.filter((i) => i.t === 'connector');
    expect(connectors).toHaveLength(4);
    for (const connector of connectors) {
      const ends = connector.c as { a: { i: string }; b: { i: string } };
      expect(stickies.has(ends.a.i)).toBe(true);
      expect(stickies.has(ends.b.i)).toBe(true);
    }
  });

  it('lists the ten built-in templates with item_count, category and a preview', async () => {
    const response = await request('board-templates');
    const { items } = (await response.json()) as { items: TemplateDto[] };
    const builtin = items.filter((t) => t.kind === 'builtin');
    expect(builtin.map((t) => t.title)).toEqual([
      'Blank board',
      'Retrospective',
      'Kanban',
      'User story map',
      'Flowchart',
      'Brainstorm',
      'SWOT analysis',
      'Customer journey map',
      '2x2 prioritisation',
      'Sprint planning',
    ]);
    expect(builtin.map((t) => t.item_count)).toEqual([0, 13, 11, 18, 12, 9, 21, 25, 19, 15]);
    expect(builtin.map((t) => t.category)).toEqual([
      'All',
      'Retrospectives',
      'Planning',
      'Planning',
      'Flows',
      'Brainstorm',
      'Planning',
      'Flows',
      'Planning',
      'Planning',
    ]);
    expect(builtin.every((t) => t.category !== '')).toBe(true);
    expect(builtin[0]?.preview).toBeNull();
    for (const template of builtin.slice(1)) {
      expect(template.preview?.shapes.length).toBeGreaterThan(0);
    }
  });
});

describe('a board made from a template (BD4 T7)', () => {
  it('seeds the document with the template items under fresh ids and records the source', async () => {
    const response = await post('boards', { template: 'retro' });
    const board = (await response.json()) as BoardDto;
    expect(board.source).toEqual({ kind: 'template', ref: 'retro' });
    expect(board.item_count).toBe(13);
    const row = [...mockBoards.boards.values()].find((b) => b.key === board.key);
    const items = readAllItems(getBoardsCollabServer().doc(row?.id ?? ''));
    expect(items).toHaveLength(13);
    const templateIds = new Set(
      (BUILTIN_TEMPLATE_DOCUMENTS['retro']?.items ?? []).map((i) => i.id),
    );
    expect(items.every((item) => !templateIds.has(item.id))).toBe(true);
    expect(items.filter((i) => i.t === 'frame')).toHaveLength(3);
    expect(items.filter((i) => i.t === 'sticky')).toHaveLength(9);
    expect(items.filter((i) => i.t === 'frame').map((i) => i.d['title'])).toEqual([
      'Start',
      'Stop',
      'Continue',
    ]);
  });

  it('remaps the flowchart connectors to the new shape ids', async () => {
    const board = (await (await post('boards', { template: 'flow' })).json()) as BoardDto;
    const row = [...mockBoards.boards.values()].find((b) => b.key === board.key);
    const items = readAllItems(getBoardsCollabServer().doc(row?.id ?? ''));
    const shapeIds = new Set(items.filter((i) => i.t === 'shape').map((i) => i.id));
    const connectors = items.filter((i) => i.t === 'connector');
    expect(connectors).toHaveLength(5);
    for (const connector of connectors) {
      const { a, b } = connector.c as { a: { i?: string }; b: { i?: string } };
      expect(shapeIds.has(a.i ?? '')).toBe(true);
      expect(shapeIds.has(b.i ?? '')).toBe(true);
    }
  });

  it('opens each template without error: every item is a known type with a frame parent that exists', async () => {
    for (const id of [
      'retro',
      'kanban',
      'storymap',
      'flow',
      'brainstorm',
      'swot',
      'journey',
      'prioritisation',
      'sprint',
    ]) {
      const board = (await (await post('boards', { template: id })).json()) as BoardDto;
      const row = [...mockBoards.boards.values()].find((b) => b.key === board.key);
      const items = readAllItems(getBoardsCollabServer().doc(row?.id ?? ''));
      expect(items).toHaveLength(board.item_count);
      const ids = new Set(items.map((i) => i.id));
      for (const item of items) {
        const parent = item.g[5];
        if (parent !== null) expect(ids.has(parent)).toBe(true);
      }
    }
  });
});

describe('save as template in the picker (BD4 T8)', () => {
  it('lists the saved template after the built-in ones, leaving the source board as it is', async () => {
    const created = (await (await post('boards', { template: 'kanban' })).json()) as BoardDto;
    const response = await post(`boards/${created.key}:saveAsTemplate`, {
      title: 'Team kanban',
      category: 'Planning',
    });
    const saved = (await response.json()) as BoardDto & { is_template: boolean };
    expect(saved.is_template).toBe(true);
    const { items } = (await (await request('board-templates')).json()) as { items: TemplateDto[] };
    expect(items.at(-1)).toMatchObject({
      title: 'Team kanban',
      kind: 'company',
      category: 'Planning',
    });
    const source = (await (await request(`boards/${created.key}`)).json()) as BoardDto & {
      is_template: boolean;
    };
    expect(source.is_template).toBe(false);
  });
});
