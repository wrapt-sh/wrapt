import { addItem, getItems, readAllItems } from '@wrapt/board-engine';
import { afterEach, describe, expect, it } from 'vitest';
import { mockBoards, resetMockBoards } from './boards';
import { getBoardsCollabServer } from './boards-collab';
import { boardVersionHandlers, MOCK_MAX_VERSIONS, mockVersionCalls } from './boards-versions';
import { endMockSession, startMockSession } from './state';
import { mockServer, request, required, tom } from './test-helpers';

interface VersionDto {
  id: string;
  kind: 'manual' | 'auto';
  label?: string | null;
  created_by: string;
  created_at: string;
  item_count: number;
}
interface OutcomeDto {
  version_id: string;
  restored: number;
  changed: number;
  removed: number;
  doc_seq?: number | null;
}

mockServer(resetMockBoards);
afterEach(() => {
  endMockSession();
});

let counter = 0;
const key = (): Record<string, string> => ({ 'Idempotency-Key': `v-${String((counter += 1))}` });
const list = async (board = 'B-7'): Promise<VersionDto[]> =>
  ((await (await request(`boards/${board}/versions`)).json()) as { items: VersionDto[] }).items;
const save = (label: unknown, board = 'B-7') =>
  request(`boards/${board}/versions`, 'POST', { label }, key());
const restore = (id: string) =>
  request(`boards/B-7/versions/${id}:restore`, 'POST', undefined, key());
const doc = () => getBoardsCollabServer().doc(required(mockBoards.boards.get('B-7')).id);

describe('the Boards versions mock (BD4 T9)', () => {
  it('lists newest first, with one automatic version on a board that has items', async () => {
    const first = await list();
    expect(first).toHaveLength(1);
    expect(first[0]?.kind).toBe('auto');
    expect(first[0]?.item_count).toBeGreaterThan(0);
    await save('Before the offsite');
    await save('After the offsite');
    const after = await list();
    expect(after.map((v) => v.label ?? null)).toEqual([
      'After the offsite',
      'Before the offsite',
      null,
    ]);
    expect(after.map((v) => v.kind)).toEqual(['manual', 'manual', 'auto']);
  });

  it('saves a named version of the current document (201)', async () => {
    const response = await save('  Draft one  ');
    expect(response.status).toBe(201);
    const version = (await response.json()) as VersionDto;
    expect(version.label).toBe('Draft one');
    expect(version.kind).toBe('manual');
    expect(version.item_count).toBe(readAllItems(doc()).length);
    expect(mockVersionCalls).toEqual([{ op: 'save', board: 'B-7', label: 'Draft one' }]);
  });

  it('refuses an empty or long name with 422', async () => {
    expect((await save('   ')).status).toBe(422);
    expect((await save('x'.repeat(256))).status).toBe(422);
    expect((await save(7)).status).toBe(422);
    expect((await save('x'.repeat(255))).status).toBe(201);
  });

  it('keeps at most 100 versions: the next save is a 409', async () => {
    const existing = (await list()).length;
    for (let i = existing; i < MOCK_MAX_VERSIONS; i += 1) {
      expect((await save(`v${String(i)}`)).status).toBe(201);
    }
    const refused = await save('one too many');
    expect(refused.status).toBe(409);
    const first = required((await list())[0]);
    const removed = await request(`boards/B-7/versions/${first.id}`, 'DELETE', undefined, key());
    expect(removed.status).toBe(204);
    expect((await save('fits again')).status).toBe(201);
  });

  it('deletes a version, and a missing one is a 404', async () => {
    const saved = (await (await save('Short lived')).json()) as VersionDto;
    const response = await request(`boards/B-7/versions/${saved.id}`, 'DELETE', undefined, key());
    expect(response.status).toBe(204);
    expect((await list()).some((v) => v.id === saved.id)).toBe(false);
    const again = await request(`boards/B-7/versions/${saved.id}`, 'DELETE', undefined, key());
    expect(again.status).toBe(404);
  });

  it('reads one version: the saved items, not the live ones, after a later edit', async () => {
    const saved = (await (await save('Known good')).json()) as VersionDto;
    const before = readAllItems(doc());
    const gone = required(before[0]);
    getItems(doc()).delete(gone.id);
    const extra = addItem(doc(), {
      t: 'sticky',
      g: [0, 0, 160, 140, 0, null],
      z: 'zzzz',
      by: 'user:test',
      ts: 1,
    });
    const response = await request(`boards/B-7/versions/${saved.id}`);
    expect(response.status).toBe(200);
    const detail = (await response.json()) as {
      version: VersionDto;
      items: { id: string; t: string; text: string }[];
    };
    expect(detail.version).toMatchObject({ id: saved.id, label: 'Known good' });
    expect(detail.items.map((i) => i.id).sort()).toEqual(before.map((i) => i.id).sort());
    expect(detail.items.some((i) => i.id === extra)).toBe(false);
    expect(detail.items.find((i) => i.id === gone.id)?.text).toBe(gone.text);
  });

  it('answers 404 for a version of another board or one that does not exist', async () => {
    const saved = (await (await save('Mine')).json()) as VersionDto;
    expect((await request(`boards/B-7/versions/no-such-version`)).status).toBe(404);
    expect((await request(`boards/B-9999/versions/${saved.id}`)).status).toBe(404);
  });

  it('serves the single-version GET beside the DELETE', () => {
    const methods = boardVersionHandlers
      .filter((h) => String(h.info.path) === '/api/v1/boards/:key/versions/:id')
      .map((h) => (h.info as { method?: unknown }).method);
    expect(methods.sort()).toEqual(['DELETE', 'GET']);
  });

  it('restores as a forward change: items come back, are set back or are removed', async () => {
    const saved = (await (await save('Known good')).json()) as VersionDto;
    const before = readAllItems(doc());
    const [gone, edited] = [required(before[0]), required(before[1])];
    doc().transact(() => {
      getItems(doc()).delete(gone.id);
      getItems(doc()).get(edited.id)?.set('lock', true);
    });
    const extra = addItem(doc(), {
      t: 'sticky',
      g: [0, 0, 160, 140, 0, null],
      z: 'zzzz',
      by: 'user:test',
      ts: 1,
    });
    const response = await restore(saved.id);
    expect(response.status).toBe(200);
    const outcome = (await response.json()) as OutcomeDto;
    expect(outcome).toMatchObject({ version_id: saved.id, restored: 1, changed: 1, removed: 1 });
    expect(outcome.doc_seq).not.toBeNull();
    const after = readAllItems(doc());
    expect(after.map((i) => i.id).sort()).toEqual(before.map((i) => i.id).sort());
    expect(after.some((i) => i.id === extra)).toBe(false);
    expect(after.find((i) => i.id === edited.id)?.lock).toBe(false);
    expect(required(mockBoards.boards.get('B-7')).itemCount).toBe(before.length);
  });

  it('answers a restore of an unchanged document with nothing changed and no sequence', async () => {
    const saved = (await (await save('Same')).json()) as VersionDto;
    const response = await restore(saved.id);
    const outcome = (await response.json()) as OutcomeDto;
    expect(outcome).toMatchObject({ restored: 0, changed: 0, removed: 0 });
    expect(outcome.doc_seq ?? null).toBeNull();
  });

  it('lets a viewer read the list only', async () => {
    required(mockBoards.boards.get('B-7')).orgRole = 'viewer';
    startMockSession(tom);
    expect((await list()).length).toBeGreaterThan(0);
    expect((await save('Nope')).status).toBe(403);
    const first = required((await list())[0]);
    expect((await restore(first.id)).status).toBe(403);
  });

  it('answers 404 for a board that does not exist', async () => {
    const response = await request('boards/B-9999/versions');
    expect(response.status).toBe(404);
  });
});
