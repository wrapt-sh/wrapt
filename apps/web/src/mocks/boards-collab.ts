import { BOARD_FORMAT_V, fromPortable, getItems, getMeta, INIT_ORIGIN } from '@wrapt/board-engine';
import {
  createCollabTestServer,
  type CollabTestServer,
  type NoteRole,
} from '@wrapt/editor/testing';
import { ws, type WebSocketHandler } from 'msw';
import { mockBoards, type BoardRow } from './boards';
import { fixtureBoardDocument } from './boards-items';
import { BUILTIN_TEMPLATE_DOCUMENTS } from './boards-templates';
import { MOCK_USERS } from './fixtures';
import { currentMockSession } from './state';

/**
 * The mock boards socket (BD3): `ws.link('<origin>/api/v1/boards/collab')` over one
 * `createCollabTestServer` from `@wrapt/editor/testing`, which speaks the frames of the Rust
 * leader. Every live board of the Boards mock is a document: a board with items is seeded from
 * the fictional retrospective (`boards-items.ts`), an empty board gets just `meta`. The user is
 * the mock session's (no session: close code 4401), the role per board is the user's role in the
 * REST mock (owner, member, or the organisation role of a non-guest). `?as=<user id>` is the test
 * hook for a second person. Boards are seeded lazily, on the first frame after they exist, so a
 * board created by the REST mock opens on a socket that was already connected.
 *
 * `ws.link` needs an absolute URL, so it is built from the page's origin.
 */
const origin = typeof location === 'undefined' ? 'http://localhost' : location.origin;
const link = ws.link(`${origin.replace(/^http/, 'ws')}/api/v1/boards/collab`);

const DEFAULT_OPTIONS = { acks: 'auto', flushMs: 250 } as const;
let options: { acks: 'auto' | 'manual'; flushMs: number } = { ...DEFAULT_OPTIONS };
let server: CollabTestServer | undefined;
/** Board ids that have a document on the server. */
const seeded = new Set<string>();

/** Chooses `manual` acknowledgements or the flush delay; call before the first connection. */
export function configureMockBoardsCollab(next: Partial<typeof options>): void {
  options = { ...options, ...next };
}

/** The socket's name of a board role: the server sends the board's own names, `owner` included. */
const socketRole = (role: BoardRow['orgRole']): NoteRole => role;

/** The role of a user on a board in the REST mock; null when the user cannot open it. */
export function boardRoleFor(board: BoardRow, userId: string): NoteRole | null {
  if (board.ownerId === userId) return 'owner';
  const member = board.members.get(userId);
  if (member !== undefined) return socketRole(member);
  const entry = MOCK_USERS.find((u) => u.user.id === userId);
  if (board.visibility === 'org' && entry !== undefined && entry.role !== 'guest') {
    return socketRole(board.orgRole);
  }
  return null;
}

/** Re-evaluates every mock user's role on a board (sharing changed). */
export function syncBoardRoles(board: BoardRow): void {
  if (server === undefined || !seeded.has(board.id)) return;
  for (const { user } of MOCK_USERS) {
    server.setRole(board.id, user.id, boardRoleFor(board, user.id));
  }
}

/**
 * The built-in template a new board came from (BD4 T7). The fixture boards also record a template
 * as their source but have their own made-up counts; only a board whose count equals the
 * template's is seeded from it.
 */
function templateDocument(board: BoardRow) {
  if (board.source?.kind !== 'template' || board.source.ref === undefined) return undefined;
  const document = BUILTIN_TEMPLATE_DOCUMENTS[board.source.ref];
  return document?.items.length === board.itemCount ? document : undefined;
}

function seed(collab: CollabTestServer, board: BoardRow): void {
  // The server only knows a document after `seed`; the board's own content is written below.
  collab.seed(board.id);
  const doc = collab.doc(board.id);
  doc.transact(() => {
    getMeta(doc).set('v', BOARD_FORMAT_V);
    getMeta(doc).set('bg', 'dots');
    getItems(doc);
  }, INIT_ORIGIN);
  const by = `user:${board.ownerId}`;
  const now = Date.parse(board.updatedAt);
  const template = templateDocument(board);
  if (template !== undefined) {
    // A board made from a built-in template starts with the template's items under fresh ids.
    fromPortable(doc, template, { mode: 'template', now, by });
  } else if (board.itemCount > 0) {
    fromPortable(doc, fixtureBoardDocument(), { mode: 'copy', now, by });
  }
  seeded.add(board.id);
  for (const { user } of MOCK_USERS) {
    collab.setRole(board.id, user.id, boardRoleFor(board, user.id));
  }
}

/** Seeds every live board that has no document yet. */
function ensureSeeded(collab: CollabTestServer): void {
  for (const board of mockBoards.boards.values()) {
    if (board.deletedAt === null && !seeded.has(board.id)) seed(collab, board);
  }
}

/** The test server, with every live board of the Boards mock seeded. */
export function getBoardsCollabServer(): CollabTestServer {
  if (server === undefined) server = createCollabTestServer(options);
  ensureSeeded(server);
  return server;
}

/** Drops the server and every document; the next connection starts from the fixtures again. */
export function resetMockBoardsCollab(): void {
  server?.dispose();
  server = undefined;
  seeded.clear();
  options = { ...DEFAULT_OPTIONS };
}

const bytesOf = async (data: unknown): Promise<Uint8Array | undefined> => {
  if (data instanceof ArrayBuffer) return new Uint8Array(data);
  if (ArrayBuffer.isView(data)) {
    return new Uint8Array(data.buffer, data.byteOffset, data.byteLength);
  }
  if (typeof Blob !== 'undefined' && data instanceof Blob) {
    return new Uint8Array(await data.arrayBuffer());
  }
  return undefined;
};

/** Test-only: a second person on the mock socket (`?as=<user id>`, a known mock user). */
export const boardsCollabUrlAs = (userId: string): string =>
  `/api/v1/boards/collab?as=${encodeURIComponent(userId)}`;

const handler = link.addEventListener('connection', ({ client }) => {
  const as = new URL(client.url).searchParams.get('as');
  const userId =
    as !== null && MOCK_USERS.some((u) => u.user.id === as) ? as : currentMockSession()?.userId;
  if (userId === undefined) {
    client.close(4401, 'unauthenticated');
    return;
  }
  const connection = getBoardsCollabServer().accept(userId, {
    send: (data) => {
      client.send(new Uint8Array(data));
    },
    close: (code) => {
      client.close(code);
    },
  });
  // Frames are handled in arrival order even when a Blob has to be read first.
  let queue: Promise<void> = Promise.resolve();
  client.addEventListener('message', (event) => {
    queue = queue.then(async () => {
      const bytes = await bytesOf(event.data);
      if (bytes === undefined) return;
      // A board created since the connection opened needs its document before the join lands.
      if (server !== undefined) ensureSeeded(server);
      connection.message(bytes);
    });
  });
  client.addEventListener('close', () => {
    connection.closed();
  });
});

/** The mock boards socket, for the browser worker and the test servers. */
export const boardsCollabHandlers: WebSocketHandler[] = [handler];
