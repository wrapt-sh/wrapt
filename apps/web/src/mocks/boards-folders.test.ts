import { afterEach, describe, expect, it } from 'vitest';
import { mockBoards, resetMockBoards } from './boards';
import { recordedMockChanges } from './realtime';
import { endMockSession, startMockSession } from './state';
import { gwen, mockServer, request, required, tom } from './test-helpers';

/** The shapes the tests read; the mocks may not import a module's types. */
interface FolderDto {
  id: string;
  name: string;
  version: number;
  board_count: number;
}
interface BoardDto {
  key: string;
  version: number;
  folder_id: string | null;
  updated_by: string;
}
interface PageDto {
  items: BoardDto[];
}
interface Problem {
  code: string;
  status: number;
  errors?: { pointer: string; code: string }[];
}

mockServer(resetMockBoards);
afterEach(() => {
  endMockSession();
});

const json = async <T>(response: Response): Promise<T> => (await response.json()) as T;
let counter = 0;
const key = (): Record<string, string> => ({ 'Idempotency-Key': `kf-${String((counter += 1))}` });
const folders = async (): Promise<FolderDto[]> =>
  (await json<{ items: FolderDto[] }>(await request('board-folders'))).items;
const folderNamed = async (name: string): Promise<FolderDto> =>
  required((await folders()).find((f) => f.name === name));
const create = (name: unknown) => request('board-folders', 'POST', { name }, key());
const board = async (ref: string): Promise<BoardDto> =>
  json<BoardDto>(await request(`boards/${ref}`));
const move = (ref: string, folderId: unknown, headers: Record<string, string> = {}) =>
  request(`boards/${ref}`, 'PATCH', { folder_id: folderId }, { ...key(), ...headers });
const keys = async (query: string): Promise<string[]> =>
  (await json<PageDto>(await request(`boards?${query}`))).items.map((b) => b.key);

describe('folders in the list', () => {
  it('lists the folders by name with the number of boards the caller can see', async () => {
    const list = await folders();
    expect(list.map((f) => [f.name, f.board_count])).toEqual([
      ['Planning', 2],
      ['Research', 2],
      ['Retros', 1],
    ]);
  });

  it('counts only live, unarchived, non-template boards the caller can read', async () => {
    const planning = await folderNamed('Planning');
    // A restricted board of Maya's (Tom is not on it), an archived one, a trashed one, a template.
    required(mockBoards.boards.get('B-7')).visibility = 'restricted';
    for (const ref of ['B-7', 'B-5', 'B-4', 'B-20']) {
      required(mockBoards.boards.get(ref)).folderId = planning.id;
    }
    expect((await folderNamed('Planning')).board_count).toBe(3);
    startMockSession(tom);
    expect((await folderNamed('Planning')).board_count).toBe(2);
  });

  it('gives each board its folder_id', async () => {
    const planning = await folderNamed('Planning');
    expect((await board('B-3')).folder_id).toBe(planning.id);
    expect((await board('B-9')).folder_id).toBeNull();
  });

  it('filters the list by a folder id and by none', async () => {
    const research = await folderNamed('Research');
    expect((await keys(`folder=${research.id}`)).sort()).toEqual(['B-12', 'B-14']);
    expect((await keys('folder=none')).sort()).toEqual(['B-9']);
    expect((await keys('folder=none&filter=mine')).sort()).toEqual([]);
  });

  it('refuses a folder parameter that is neither none nor an id', async () => {
    const response = await request('boards?folder=planning');
    expect(response.status).toBe(422);
    expect((await json<Problem>(response)).errors?.[0]?.pointer).toBe('/folder');
  });

  it('refuses guests the folders', async () => {
    startMockSession(gwen);
    expect((await request('board-folders')).status).toBe(403);
    expect((await create('Mine')).status).toBe(403);
  });
});

describe('creating, renaming and deleting a folder', () => {
  it('creates a folder: 201 with Location, ETag and a count of 0', async () => {
    const response = await create('  Customers ');
    expect(response.status).toBe(201);
    const folder = await json<FolderDto>(response);
    expect(folder).toMatchObject({ name: 'Customers', version: 1, board_count: 0 });
    expect(response.headers.get('Location')).toBe(`/api/v1/board-folders/${folder.id}`);
    expect(response.headers.get('ETag')).toBe('"1"');
    expect((await folders()).map((f) => f.name)).toEqual([
      'Customers',
      'Planning',
      'Research',
      'Retros',
    ]);
  });

  it('refuses an empty name, a name over 80 characters and a duplicate ignoring case', async () => {
    for (const name of ['', '   ', 'x'.repeat(81), 7]) {
      const response = await create(name);
      expect(response.status).toBe(422);
      expect((await json<Problem>(response)).errors?.[0]?.pointer).toBe('/name');
    }
    expect((await create('x'.repeat(80))).status).toBe(201);
    const clash = await create('PLANNING');
    expect(clash.status).toBe(422);
    expect((await json<Problem>(clash)).errors?.[0]?.code).toBe('duplicate');
  });

  it('holds at most 200 folders', async () => {
    for (let n = mockBoards.folders.size; n < 200; n += 1) {
      const id = `0198f0c0-3100-7000-8000-${String(1000 + n).padStart(12, '0')}`;
      mockBoards.folders.set(id, {
        id,
        name: `Folder ${String(n)}`,
        version: 1,
        createdAt: '2026-10-01T00:00:00Z',
        updatedAt: '2026-10-01T00:00:00Z',
      });
    }
    const response = await create('One too many');
    expect(response.status).toBe(409);
  });

  it('renames with If-Match and bumps the version; the same name changes nothing', async () => {
    const retros = await folderNamed('Retros');
    const same = await request(
      `board-folders/${retros.id}`,
      'PATCH',
      { name: 'Retros' },
      { ...key(), 'If-Match': '"1"' },
    );
    expect(same.status).toBe(200);
    expect((await json<FolderDto>(same)).version).toBe(1);
    const renamed = await request(
      `board-folders/${retros.id}`,
      'PATCH',
      { name: 'Retrospectives' },
      { ...key(), 'If-Match': '"1"' },
    );
    expect(renamed.status).toBe(200);
    expect(renamed.headers.get('ETag')).toBe('"2"');
    expect(await json<FolderDto>(renamed)).toMatchObject({
      name: 'Retrospectives',
      board_count: 1,
    });
  });

  it('refuses a stale If-Match with 412 and a clashing rename with 422', async () => {
    const retros = await folderNamed('Retros');
    const stale = await request(
      `board-folders/${retros.id}`,
      'PATCH',
      { name: 'Later' },
      { ...key(), 'If-Match': '"9"' },
    );
    expect(stale.status).toBe(412);
    const clash = await request(
      `board-folders/${retros.id}`,
      'PATCH',
      { name: 'planning' },
      { ...key(), 'If-Match': '"1"' },
    );
    expect(clash.status).toBe(422);
  });

  it('answers 404 for a folder that does not exist', async () => {
    const id = '0198f0c0-3100-7000-8000-00000000ffff';
    expect((await request(`board-folders/${id}`, 'PATCH', { name: 'x' }, key())).status).toBe(404);
    expect((await request(`board-folders/${id}`, 'DELETE', undefined, key())).status).toBe(404);
  });

  it('deletes a folder: its boards are unfiled with a new version and one moved event each', async () => {
    const research = await folderNamed('Research');
    const before = await board('B-12');
    // Archived and trashed boards in the folder are unfiled too.
    required(mockBoards.boards.get('B-5')).folderId = research.id;
    const seen = recordedMockChanges().length;
    const response = await request(`board-folders/${research.id}`, 'DELETE', undefined, {
      ...key(),
      'If-Match': '"1"',
    });
    expect(response.status).toBe(204);
    expect((await folders()).map((f) => f.name)).toEqual(['Planning', 'Retros']);
    const after = await board('B-12');
    expect(after.folder_id).toBeNull();
    expect(after.version).toBe(before.version + 1);
    expect(required(mockBoards.boards.get('B-5')).folderId).toBeNull();
    expect(required(mockBoards.boards.get('B-5')).version).toBe(2);
    // A pre-delete If-Match on such a board is refused.
    const refused = await move('B-12', null, { 'If-Match': `"${String(before.version)}"` });
    expect(refused.status).toBe(412);
    const moved = recordedMockChanges()
      .slice(seen)
      .filter((c) => c.frame['event_type'] === 'boards.board.moved')
      .map((c) => c.frame['ref']);
    expect(moved.sort()).toEqual(['B-12', 'B-14', 'B-5']);
  });

  it('refuses a delete with a stale If-Match', async () => {
    const research = await folderNamed('Research');
    const response = await request(`board-folders/${research.id}`, 'DELETE', undefined, {
      ...key(),
      'If-Match': '"5"',
    });
    expect(response.status).toBe(412);
    expect(await folders()).toHaveLength(3);
  });
});

describe('moving a board', () => {
  it('files a board with folder_id, bumps its version and takes it out with null', async () => {
    const retros = await folderNamed('Retros');
    const before = await board('B-9');
    const filed = await move('B-9', retros.id, { 'If-Match': `"${String(before.version)}"` });
    expect(filed.status).toBe(200);
    expect(await json<BoardDto>(filed)).toMatchObject({
      folder_id: retros.id,
      version: before.version + 1,
    });
    expect((await folderNamed('Retros')).board_count).toBe(2);
    const out = await move('B-9', null);
    expect((await json<BoardDto>(out)).folder_id).toBeNull();
    expect((await folderNamed('Retros')).board_count).toBe(1);
  });

  it('refuses an unknown folder with 422 on /folder_id', async () => {
    const response = await move('B-9', '0198f0c0-3100-7000-8000-00000000ffff');
    expect(response.status).toBe(422);
    expect((await json<Problem>(response)).errors?.[0]?.pointer).toBe('/folder_id');
    expect((await board('B-9')).folder_id).toBeNull();
  });

  it('changes nothing when the board is already in that folder', async () => {
    const planning = await folderNamed('Planning');
    const before = await board('B-3');
    const response = await move('B-3', planning.id);
    expect(response.status).toBe(200);
    expect((await json<BoardDto>(response)).version).toBe(before.version);
  });

  it('needs the editor role', async () => {
    startMockSession(tom);
    const planning = await folderNamed('Planning');
    // A read-only board of Maya's.
    required(mockBoards.boards.get('B-11')).orgRole = 'viewer';
    expect((await move('B-11', planning.id)).status).toBe(403);
  });
});
