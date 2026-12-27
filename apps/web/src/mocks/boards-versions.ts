import type { BoardVersion, RestoreOutcome } from '@wrapt/api-client/platform';
import { getItems, readAllItems, readItemMap, toPortable } from '@wrapt/board-engine';
import { http, HttpResponse, type HttpHandler } from 'msw';
import * as Y from 'yjs';
import { mockBoardRole, mockBoards, type BoardRow } from './boards';
import { getBoardsCollabServer } from './boards-collab';
import { authenticate, authenticateUnsafe, problem } from './http';

/**
 * `/api/v1/boards/{key}/versions*` for `pnpm dev:mock`, the tests and e2e (BD4 T9): list (newest
 * first), read one (the saved items as portable JSON, decoded from the version's own Yjs
 * snapshot, so a later edit never shows in it), save (named, at most 100, 409 past it), delete,
 * and `:restore`.
 *
 * A version keeps the document as a Yjs update. Restore is one forward change of the live
 * document on the mock collaboration server, so every open session converges through the
 * socket: items that were gone come back with their ids (`restored`), items whose fields differ
 * are set back (`changed`), items added since are deleted (`removed`). The first read of a board
 * with items finds one automatic version, as the server's daily one. State follows
 * `mockBoards`: `resetMockBoards()` starts it again.
 */

export const MOCK_MAX_VERSIONS = 100;
const LABEL_MAX = 255;

interface VersionRow {
  id: string;
  kind: 'manual' | 'auto';
  label: string | null;
  createdAt: string;
  createdBy: string;
  docSeq: number;
  itemCount: number;
  snapshot: Uint8Array;
}

export interface VersionCall {
  op: 'save' | 'delete' | 'restore';
  board: string;
  label?: string;
  versionId?: string;
}

const rows = new Map<string, VersionRow[]>();
/** The writes the mock saw, in order (the tests assert the restore flow with it). */
export const mockVersionCalls: VersionCall[] = [];
let owner: Map<string, BoardRow> | undefined;
let counter = 0;

/** Versions follow the boards mock: a reset of the boards (a new `Map`) starts them again. */
function sync(): void {
  if (owner === mockBoards.boards) return;
  owner = mockBoards.boards;
  rows.clear();
  mockVersionCalls.length = 0;
  counter = 0;
}

const nextId = (): string => {
  counter += 1;
  return `0198f0c0-4000-7000-8000-${String(counter).padStart(12, '0')}`;
};

const docOf = (board: BoardRow): Y.Doc => getBoardsCollabServer().doc(board.id);

function snapshotRow(
  board: BoardRow,
  kind: 'manual' | 'auto',
  label: string | null,
  createdAt: string,
  createdBy: string,
): VersionRow {
  const doc = docOf(board);
  const itemCount = readAllItems(doc).length;
  return {
    id: nextId(),
    kind,
    label,
    createdAt,
    createdBy,
    docSeq: counter,
    itemCount,
    snapshot: Y.encodeStateAsUpdate(doc),
  };
}

function versionsOf(board: BoardRow): VersionRow[] {
  sync();
  let list = rows.get(board.key);
  if (list === undefined) {
    list = [];
    if (board.itemCount > 0) {
      list.push(snapshotRow(board, 'auto', null, board.updatedAt, board.updatedBy));
    }
    rows.set(board.key, list);
  }
  return list;
}

const toDto = (row: VersionRow): BoardVersion => ({
  id: row.id,
  kind: row.kind,
  label: row.label,
  created_at: row.createdAt,
  created_by: row.createdBy,
  doc_seq: row.docSeq,
  item_count: row.itemCount,
});

const noStore = { 'Cache-Control': 'no-store' };
const rank = { viewer: 0, commenter: 1, editor: 2, owner: 3 } as const;

/** The board the caller can read, or the 404. `write` needs an editor. */
function access(param: string, write: boolean): { board: BoardRow } | { failure: Response } {
  const board =
    mockBoards.boards.get(param.toUpperCase()) ??
    [...mockBoards.boards.values()].find((b) => b.id === param);
  const role = board === undefined ? undefined : mockBoardRole(board.key);
  if (board === undefined || role === undefined) {
    return { failure: problem(404, 'not_found', 'Board not found') };
  }
  if (write && rank[role] < rank.editor) {
    return {
      failure: problem(403, 'forbidden', 'This request was refused', {
        detail: 'You cannot change this board.',
      }),
    };
  }
  return { board };
}

async function jsonObject(request: Request): Promise<Record<string, unknown> | undefined> {
  const body: unknown = await request.json().catch(() => undefined);
  return typeof body === 'object' && body !== null && !Array.isArray(body)
    ? (body as Record<string, unknown>)
    : undefined;
}

/** Sets the live document back to `snapshot` as one transaction; returns what it changed. */
function applySnapshot(board: BoardRow, snapshot: Uint8Array): Omit<RestoreOutcome, 'version_id'> {
  const doc = docOf(board);
  const old = new Y.Doc();
  Y.applyUpdate(old, snapshot);
  const before = getItems(old);
  const items = getItems(doc);
  let restored = 0;
  let changed = 0;
  let removed = 0;
  doc.transact(() => {
    before.forEach((item, id) => {
      const current = items.get(id);
      if (current === undefined) {
        items.set(id, item.clone());
        restored += 1;
      } else if (
        JSON.stringify(readItemMap(current, id)) !== JSON.stringify(readItemMap(item, id))
      ) {
        items.set(id, item.clone());
        changed += 1;
      }
    });
    for (const id of Array.from(items.keys())) {
      if (!before.has(id)) {
        items.delete(id);
        removed += 1;
      }
    }
  }, 'mock-restore');
  board.itemCount = readAllItems(doc).length;
  counter += 1;
  return {
    restored,
    changed,
    removed,
    doc_seq: restored + changed + removed === 0 ? null : counter,
  };
}

export const boardVersionHandlers: HttpHandler[] = [
  http.get<{ key: string }>('/api/v1/boards/:key/versions', ({ params }) => {
    const auth = authenticate();
    if (auth instanceof Response) return auth;
    const found = access(params.key, false);
    if ('failure' in found) return found.failure;
    const items = versionsOf(found.board).map(toDto).reverse();
    return HttpResponse.json({ items }, { headers: noStore });
  }),

  http.get<{ key: string; id: string }>('/api/v1/boards/:key/versions/:id', ({ params }) => {
    const auth = authenticate();
    if (auth instanceof Response) return auth;
    const found = access(params.key, false);
    if ('failure' in found) return found.failure;
    const row = versionsOf(found.board).find((r) => r.id === params.id);
    if (row === undefined) return problem(404, 'not_found', 'Version not found');
    const saved = new Y.Doc();
    Y.applyUpdate(saved, row.snapshot);
    const items = toPortable(saved, { mode: 'export' }).items;
    return HttpResponse.json({ version: toDto(row), items }, { headers: noStore });
  }),

  http.post<{ key: string }>('/api/v1/boards/:key/versions', async ({ params, request }) => {
    const auth = authenticateUnsafe(request);
    if (auth instanceof Response) return auth;
    const found = access(params.key, true);
    if ('failure' in found) return found.failure;
    const body = await jsonObject(request);
    const label = typeof body?.label === 'string' ? body.label.trim() : '';
    if (label === '' || label.length > LABEL_MAX) {
      const message = 'The name has 1 to 255 characters.';
      return problem(422, 'validation_failed', 'Invalid request', {
        detail: message,
        errors: [{ pointer: '/label', code: 'invalid', message }],
      });
    }
    const list = versionsOf(found.board);
    if (list.length >= MOCK_MAX_VERSIONS) {
      return problem(409, 'conflict', 'Conflict', {
        detail: 'A board keeps at most 100 versions; delete one first.',
      });
    }
    const row = snapshotRow(
      found.board,
      'manual',
      label,
      new Date().toISOString(),
      auth.session.userId,
    );
    list.push(row);
    mockVersionCalls.push({ op: 'save', board: found.board.key, label });
    return HttpResponse.json(toDto(row), { status: 201, headers: noStore });
  }),

  http.delete<{ key: string; id: string }>(
    '/api/v1/boards/:key/versions/:id',
    ({ params, request }) => {
      const auth = authenticateUnsafe(request);
      if (auth instanceof Response) return auth;
      const found = access(params.key, true);
      if ('failure' in found) return found.failure;
      const list = versionsOf(found.board);
      const at = list.findIndex((r) => r.id === params.id);
      if (at < 0) return problem(404, 'not_found', 'Version not found');
      list.splice(at, 1);
      mockVersionCalls.push({ op: 'delete', board: found.board.key, versionId: params.id });
      return new HttpResponse(null, { status: 204 });
    },
  ),

  http.post<{ key: string; id: string }>(
    '/api/v1/boards/:key/versions/:id\\:restore',
    ({ params, request }) => {
      const auth = authenticateUnsafe(request);
      if (auth instanceof Response) return auth;
      const found = access(params.key, true);
      if ('failure' in found) return found.failure;
      const row = versionsOf(found.board).find((r) => r.id === params.id);
      if (row === undefined) return problem(404, 'not_found', 'Version not found');
      const outcome = applySnapshot(found.board, row.snapshot);
      mockVersionCalls.push({ op: 'restore', board: found.board.key, versionId: row.id });
      return HttpResponse.json({ ...outcome, version_id: row.id }, { headers: noStore });
    },
  ),
];

/** For the tests that need to count what the mock holds. */
export const mockVersionRows = (boardKey: string): readonly VersionRow[] => {
  sync();
  return rows.get(boardKey) ?? [];
};
