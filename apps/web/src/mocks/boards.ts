import type { ResolvedRefDto } from '@wrapt/api-client/platform';
import {
  PORTABLE_FORMAT,
  PORTABLE_VERSION,
  type PortableBoard,
  type PortableItem,
} from '@wrapt/board-engine';
import { delay, http, HttpResponse, type HttpHandler } from 'msw';
import {
  BUILTIN_TEMPLATES,
  FIXTURE_BOARDS,
  FIXTURE_FOLDER_OF,
  FIXTURE_FOLDERS,
  FIXTURE_LAST_NUMBER,
  userId,
  type FixtureRole,
} from './boards-fixtures';
import { BUILTIN_TEMPLATE_DOCUMENTS } from './boards-templates';
import { MOCK_USERS } from './fixtures';
import {
  authenticate,
  authenticateUnsafe,
  decodeCursor,
  encodeCursor,
  etag,
  idempotencyStore,
  listParams,
  problem,
  roleOf,
  type Authed,
} from './http';
import { commitChange } from './realtime';

/**
 * `/api/v1/boards*` and `/api/v1/board-templates` for `pnpm dev:mock` and the tests (BD3): the
 * REST contract of `crates/modules/boards` (BD1b) with its rules where the screens
 * depend on them. The list filters All, Mine, Starred, Templates, Archived and Trash with search
 * and sort; create (blank or from a template), merge-patch, `:star`/`:unstar`, the lifecycle commands,
 * duplicate, `:saveAsTemplate`, `:opened`, members and the workspace folders (`/api/v1/board-folders`,
 * `folder_id` of a patch, the `folder` list filter; BD7b). Writes honour `Idempotency-Key` and send the realtime `change`
 * frames of the server's feed (`entity:B-n` and `collection:boards`). Fictional data.
 *
 * Test toggles live on `mockBoards`; `resetMockBoards()` restores the data and clears them.
 */

type Role = FixtureRole;
const ROLE_RANK: Record<Role, number> = { viewer: 0, commenter: 1, editor: 2, owner: 3 };
const ORG_ROLES: readonly string[] = ['viewer', 'commenter', 'editor'];
const VISIBILITIES: readonly string[] = ['org', 'restricted'];
const AGENT_POLICIES: readonly string[] = ['direct', 'review', 'read_only'];
const FILTERS: readonly string[] = ['all', 'mine', 'starred', 'templates', 'archived', 'trash'];
const UUID = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i;
const SORTS: readonly string[] = ['opened', 'edited', 'created', 'title'];
export const FOLDER_NAME_MAX = 80;
export const FOLDERS_MAX = 200;
export const TITLE_MAX = 255;
export const DESCRIPTION_MAX = 10_000;

export interface BoardRow {
  id: string;
  number: number;
  key: string;
  title: string;
  description: string;
  ownerId: string;
  visibility: 'org' | 'restricted';
  orgRole: Role;
  agentPolicy: string;
  dataClass: string | null;
  isTemplate: boolean;
  templateCategory: string | null;
  /** `frame` for a company frame template (`:saveFrameAsTemplate`); absent means a board. */
  templateKind?: 'board' | 'frame';
  /** The portable document of a frame template, served by `GET /board-templates/{key}/items`. */
  templateItems?: PortableBoard;
  source: { kind: string; ref?: string } | null;
  itemCount: number;
  /** The folder the board is filed in, by id; `null` for none. */
  folderId: string | null;
  /** The rendered thumbnail's file id, set by `POST /boards/{key}:setThumbnail`. */
  thumbnailFileId?: string | null;
  version: number;
  createdAt: string;
  createdBy: string;
  updatedAt: string;
  updatedBy: string;
  archivedAt: string | null;
  deletedAt: string | null;
  members: Map<string, Role>;
  stars: Set<string>;
  opened: Map<string, string>;
}

export interface FolderRow {
  id: string;
  name: string;
  version: number;
  createdAt: string;
  updatedAt: string;
}

export interface MockBoards {
  boards: Map<string, BoardRow>;
  nextNumber: number;
  /** The workspace folders by id. */
  folders: Map<string, FolderRow>;
  nextFolder: number;
  /** Every unsafe request the mock saw, for the tests. */
  writes: {
    method: string;
    path: string;
    idempotencyKey: string | null;
    ifMatch: string | null;
    body: unknown;
  }[];
  /** The next `times` writes answer `status` (and `detail`). */
  failWrites: { status: number; times: number; detail?: string } | undefined;
  /** Every answer waits this long. */
  delayMs: number;
}

const uuid = (n: number): string => `0198f0c0-3000-7000-8000-${String(n).padStart(12, '0')}`;
const folderUuid = (n: number): string => `0198f0c0-3100-7000-8000-${String(n).padStart(12, '0')}`;

function initialFolders(): Map<string, FolderRow> {
  return new Map(
    FIXTURE_FOLDERS.map((f) => [
      folderUuid(f.number),
      {
        id: folderUuid(f.number),
        name: f.name,
        version: 1,
        createdAt: f.createdAt,
        updatedAt: f.createdAt,
      },
    ]),
  );
}

function initialBoards(): Map<string, BoardRow> {
  const boards = new Map<string, BoardRow>();
  for (const f of FIXTURE_BOARDS) {
    const key = `B-${String(f.number)}`;
    const owner = userId(f.owner);
    const folderNo = FIXTURE_FOLDER_OF[f.number];
    boards.set(key, {
      id: uuid(f.number),
      number: f.number,
      key,
      title: f.title,
      description: f.description,
      ownerId: owner,
      visibility: f.visibility,
      orgRole: f.orgRole,
      agentPolicy: 'review',
      dataClass: null,
      isTemplate: f.isTemplate === true,
      templateCategory: f.templateCategory ?? null,
      source: f.source,
      itemCount: f.itemCount,
      folderId: folderNo === undefined ? null : folderUuid(folderNo),
      version: 1,
      createdAt: f.createdAt,
      createdBy: owner,
      updatedAt: f.updatedAt,
      updatedBy: owner,
      archivedAt: f.archivedAt ?? null,
      deletedAt: f.deletedAt ?? null,
      members: new Map(f.members.map(([user, role]) => [userId(user), role])),
      stars: new Set(f.starredBy.map(userId)),
      opened: new Map(f.opened.map(([user, at]) => [userId(user), at])),
    });
  }
  return boards;
}

function initial(): Pick<MockBoards, 'boards' | 'nextNumber' | 'folders' | 'nextFolder'> {
  return {
    boards: initialBoards(),
    nextNumber: FIXTURE_LAST_NUMBER + 1,
    folders: initialFolders(),
    nextFolder: FIXTURE_FOLDERS.length + 1,
  };
}

export const mockBoards: MockBoards = {
  ...initial(),
  writes: [],
  failWrites: undefined,
  delayMs: 0,
};

const store = idempotencyStore();

export function resetMockBoards(): void {
  Object.assign(mockBoards, initial());
  mockBoards.writes = [];
  mockBoards.failWrites = undefined;
  mockBoards.delayMs = 0;
  store.clear();
}

const noStore = { 'Cache-Control': 'no-store' };
const forbidden = (detail = 'You cannot change this board.') =>
  problem(403, 'forbidden', 'This request was refused', { detail });
const notFound = () => problem(404, 'not_found', 'Board not found');
const invalid = (pointer: string, message: string, code = 'invalid') =>
  problem(422, 'validation_failed', 'Invalid request', {
    detail: message,
    errors: [{ pointer, code, message }],
  });

const live = (b: BoardRow): boolean => b.deletedAt === null;
const isRecord = (value: unknown): value is Record<string, unknown> =>
  typeof value === 'object' && value !== null && !Array.isArray(value);

/** The caller's effective role: the owner, a member, or the org role of a non-guest. */
function roleIn(b: BoardRow, auth: Authed): Role | null {
  const user = auth.session.userId;
  if (b.ownerId === user) return 'owner';
  const member = b.members.get(user);
  if (member !== undefined) return member;
  if (b.visibility === 'org' && roleOf(auth) !== 'guest') return b.orgRole;
  return null;
}
/**
 * The signed-in user's role on board `ref` (`B-n`), or undefined when the board is missing, in the
 * trash or not visible to them. The files mock decides ownership of an upload with it.
 */
export function mockBoardRole(ref: string): Role | undefined {
  const board = mockBoards.boards.get(ref);
  const auth = authenticate();
  if (!board || !live(board) || auth instanceof Response) return undefined;
  return roleIn(board, auth) ?? undefined;
}
const atLeast = (role: Role | null, needed: Role): boolean =>
  role !== null && ROLE_RANK[role] >= ROLE_RANK[needed];

function toRecord(b: BoardRow, auth: Authed) {
  const user = auth.session.userId;
  return {
    id: b.id,
    key: b.key,
    ref: b.key,
    version: b.version,
    title: b.title,
    description: b.description,
    owner_id: b.ownerId,
    visibility: b.visibility,
    org_role: b.orgRole,
    agent_policy: b.agentPolicy,
    data_class: b.dataClass,
    is_template: b.isTemplate,
    template_scope: b.isTemplate ? 'company' : null,
    template_category: b.templateCategory,
    source: b.source,
    thumbnail_file_id: b.thumbnailFileId ?? null,
    item_count: b.itemCount,
    folder_id: b.folderId,
    my_role: roleIn(b, auth),
    starred: b.stars.has(user),
    last_opened_at: b.opened.get(user) ?? null,
    created_at: b.createdAt,
    created_by: b.createdBy,
    updated_at: b.updatedAt,
    updated_by: b.updatedBy,
    archived_at: b.archivedAt,
    deleted_at: b.deletedAt,
  };
}

const findBoard = (param: string): BoardRow | undefined =>
  mockBoards.boards.get(param.toUpperCase()) ??
  [...mockBoards.boards.values()].find((b) => b.id === param);

/** A board the caller can read (a trashed one only for `trashed`), or the failure. */
function readable(auth: Authed, param: string, options: { trashed?: boolean } = {}) {
  const board = findBoard(param);
  if (!board || roleIn(board, auth) === null) return notFound();
  if (!live(board) && options.trashed !== true) return notFound();
  return board;
}

function injectedFailure(): Response | undefined {
  const failure = mockBoards.failWrites;
  if (failure && failure.times > 0) {
    failure.times -= 1;
    const code = failure.status >= 500 ? 'internal' : 'validation_failed';
    return problem(
      failure.status,
      code,
      code,
      failure.detail === undefined ? {} : { detail: failure.detail },
    );
  }
  return undefined;
}

async function readBody(request: Request): Promise<unknown> {
  const text = await request.text();
  if (text === '') return undefined;
  try {
    return JSON.parse(text) as unknown;
  } catch {
    return Symbol.for('invalid-json');
  }
}

interface WriteContext {
  auth: Authed;
  body: Record<string, unknown>;
  request: Request;
}

/** The shared shape of a write: session and CSRF, the body, the log, failures and replays. */
async function write(
  request: Request,
  options: { body?: 'required' | 'optional' },
  run: (context: WriteContext) => Response | Promise<Response>,
): Promise<Response> {
  const auth = authenticateUnsafe(request);
  if (auth instanceof Response) return auth;
  const raw = await readBody(request);
  mockBoards.writes.push({
    method: request.method,
    path: new URL(request.url).pathname,
    idempotencyKey: request.headers.get('Idempotency-Key'),
    ifMatch: request.headers.get('If-Match'),
    body: typeof raw === 'symbol' ? undefined : raw,
  });
  if (mockBoards.delayMs > 0) await delay(mockBoards.delayMs);
  const failure = injectedFailure();
  if (failure) return failure;
  if (typeof raw === 'symbol' || (raw !== undefined && !isRecord(raw)))
    return invalid('', 'The body must be a JSON object.');
  if (options.body === 'required' && raw === undefined) return invalid('', 'The body is required.');
  const body = raw ?? {};
  const user = auth.session.userId;
  const release = await store.lock(request, user);
  try {
    const replay = store.replay(request, user, body);
    if (replay) return replay;
    const response = await run({ auth, body, request });
    return response.ok ? store.remember(request, user, body, response) : response;
  } finally {
    release();
  }
}

async function read(): Promise<Authed | Response> {
  const auth = authenticate();
  if (mockBoards.delayMs > 0) await delay(mockBoards.delayMs);
  return auth;
}

function changed(
  board: BoardRow,
  event: string,
  op: 'created' | 'updated' | 'deleted',
  request: Request,
): void {
  const clientKey = request.headers.get('Idempotency-Key');
  commitChange([`entity:${board.key}`, 'collection:boards'], {
    ref: board.key,
    event_type: `boards.board.${event}`,
    op,
    version: board.version,
    ...(clientKey === null ? {} : { client_key: clientKey }),
  });
}

function touch(board: BoardRow, auth: Authed): void {
  board.version += 1;
  board.updatedAt = new Date().toISOString();
  board.updatedBy = auth.session.userId;
}

/** The record as the single-board routes answer it: with the ETag. */
const respond = (board: BoardRow, auth: Authed, status = 200, extra: Record<string, string> = {}) =>
  HttpResponse.json(toRecord(board, auth), {
    status,
    headers: { ...noStore, ...etag(board.version), ...extra },
  });

/** A title of 1 to 255 characters after trimming, else the failure. */
/** A body field as text; anything that is not a string is empty and so never a valid choice. */
function textOf(value: unknown): string {
  return typeof value === 'string' ? value : '';
}

function titleProblem(value: unknown): Response | undefined {
  if (typeof value !== 'string' || value.trim() === '' || value.trim().length > TITLE_MAX)
    return invalid('/title', 'The title has 1 to 255 characters.');
  return undefined;
}
function descriptionProblem(value: unknown): Response | undefined {
  if (typeof value !== 'string' || value.length > DESCRIPTION_MAX)
    return invalid('/description', 'The description has up to 10,000 characters.');
  return undefined;
}

/** A live board the user can read, as the ref resolver answers it. */
export function resolveMockBoard(ref: string, user: string): ResolvedRefDto | undefined {
  const board = mockBoards.boards.get(ref.toUpperCase());
  if (!board || !live(board)) return undefined;
  const visible = board.ownerId === user || board.members.has(user) || board.visibility === 'org';
  if (!visible) return undefined;
  return {
    ref: board.key,
    canonical_ref: board.key,
    id: board.id,
    module: 'boards',
    entity_type: 'board',
    title: board.title,
    chip_state: null,
    state: 'active',
    url: `/boards/${board.key}`,
  };
}

const byTitle = (a: BoardRow, b: BoardRow): number => {
  const x = a.title.toLowerCase();
  const y = b.title.toLowerCase();
  return x < y ? -1 : x > y ? 1 : a.number - b.number;
};

/** The boards of `filter` the caller can see, searched and sorted. */
function listFor(auth: Authed, params: URLSearchParams): BoardRow[] | Response {
  const user = auth.session.userId;
  const filter = params.get('filter') ?? 'all';
  const sort = params.get('sort') ?? 'opened';
  if (!FILTERS.includes(filter)) return problem(422, 'invalid_query', 'Unknown filter');
  if (!SORTS.includes(sort)) return problem(422, 'invalid_query', 'Unknown sort');
  const needle = (params.get('q') ?? '').trim().toLowerCase();
  let rows = [...mockBoards.boards.values()].filter((b) => roleIn(b, auth) !== null);
  const active = (b: BoardRow) => live(b) && b.archivedAt === null;
  switch (filter) {
    case 'all':
      rows = rows.filter((b) => active(b) && !b.isTemplate);
      break;
    case 'mine':
      rows = rows.filter((b) => active(b) && !b.isTemplate && b.ownerId === user);
      break;
    case 'starred':
      rows = rows.filter((b) => active(b) && b.stars.has(user));
      break;
    case 'templates':
      rows = rows.filter((b) => active(b) && b.isTemplate);
      break;
    case 'archived':
      rows = rows.filter((b) => live(b) && b.archivedAt !== null);
      break;
    default:
      rows = rows.filter((b) => !live(b) && b.ownerId === user);
  }
  if (needle !== '') rows = rows.filter((b) => b.title.toLowerCase().includes(needle));
  const folder = params.get('folder');
  if (folder !== null) {
    if (folder !== 'none' && !UUID.test(folder))
      return invalid('/folder', 'The folder is `none` or a folder id.');
    rows = rows.filter((b) => (folder === 'none' ? b.folderId === null : b.folderId === folder));
  }
  const opened = (b: BoardRow): string => b.opened.get(user) ?? b.updatedAt;
  const newest = (pick: (b: BoardRow) => string) => (a: BoardRow, b: BoardRow) =>
    pick(a) < pick(b) ? 1 : pick(a) > pick(b) ? -1 : b.number - a.number;
  if (sort === 'title') rows.sort(byTitle);
  else if (sort === 'created') rows.sort(newest((b) => b.createdAt));
  else if (sort === 'edited') rows.sort(newest((b) => b.updatedAt));
  else rows.sort(newest(opened));
  return rows;
}

function pageOf(rows: BoardRow[], params: URLSearchParams, auth: Authed): Response {
  const raw = params.get('limit');
  const limit = raw === null ? 50 : /^\d+$/.test(raw) ? Number(raw) : NaN;
  if (!Number.isInteger(limit) || limit < 1 || limit > 200)
    return problem(422, 'invalid_query', 'limit must be from 1 to 200');
  const cursor = params.get('cursor');
  const decoded = cursor === null ? 0 : (decodeCursor(cursor) as { offset?: number } | undefined);
  const start = typeof decoded === 'number' ? decoded : (decoded?.offset ?? NaN);
  if (!Number.isInteger(start) || start < 0) return problem(400, 'invalid_query', 'Invalid cursor');
  return HttpResponse.json(
    {
      items: rows.slice(start, start + limit).map((b) => toRecord(b, auth)),
      next_cursor: start + limit < rows.length ? encodeCursor({ offset: start + limit }) : null,
    },
    { headers: noStore },
  );
}

/** The number of items a built-in template starts a board with (Blank: none). */
function templateItemCount(id: string): number {
  return BUILTIN_TEMPLATE_DOCUMENTS[id]?.items.length ?? 0;
}

/** A frame with two stickies, the content of a frame template saved in the mock. */
function sampleFrame(title: string): PortableBoard {
  const base = { r: 0, s: {}, d: {}, text: '' };
  const items: PortableItem[] = [
    { ...base, id: 'mf0000000001', t: 'frame', x: 0, y: 0, w: 440, h: 360, z: 'a01', d: { title } },
    {
      ...base,
      id: 'mf0000000002',
      t: 'sticky',
      x: 30,
      y: 80,
      w: 160,
      h: 140,
      z: 'a02',
      text: 'First idea',
      p: 'mf0000000001',
    },
    {
      ...base,
      id: 'mf0000000003',
      t: 'sticky',
      x: 230,
      y: 80,
      w: 160,
      h: 140,
      z: 'a03',
      text: 'Second idea',
      p: 'mf0000000001',
    },
  ] as PortableItem[];
  return { format: PORTABLE_FORMAT, version: PORTABLE_VERSION, items };
}

/** The picker's entries: the built-in templates, then the company template boards. */
function templatesFor(auth: Authed, kind: 'board' | 'frame' = 'board') {
  const user = auth.session.userId;
  const builtin = BUILTIN_TEMPLATES.map((t) => ({
    id: t.id,
    kind: 'builtin',
    title: t.title,
    description: t.description,
    category: t.category,
    item_count: templateItemCount(t.id),
    shape: 'board',
    preview: t.preview,
    ref: null,
    thumbnail_file_id: null,
    owner_id: null,
    editable: false,
  }));
  const company = [...mockBoards.boards.values()]
    .filter(
      (b) =>
        b.isTemplate &&
        (b.templateKind ?? 'board') === kind &&
        live(b) &&
        b.archivedAt === null &&
        roleIn(b, auth) !== null,
    )
    .sort(byTitle)
    .map((b) => ({
      id: b.key,
      kind: 'company',
      title: b.title,
      description: b.description,
      category: b.templateCategory ?? 'Company',
      item_count: b.itemCount,
      shape: b.templateKind ?? 'board',
      preview: null,
      ref: b.key,
      thumbnail_file_id: null,
      owner_id: b.ownerId,
      editable: b.ownerId === user || roleOf(auth) === 'admin',
    }));
  return kind === 'frame' ? company : [...builtin, ...company];
}

/** What a new board starts with, from a template id or key; `undefined` for an unknown one. */
function templateStart(
  template: string,
  auth: Authed,
): { title: string; itemCount: number; ref: string } | undefined {
  const builtin = BUILTIN_TEMPLATES.find((t) => t.id === template);
  if (builtin) {
    const itemCount = templateItemCount(builtin.id);
    return { title: builtin.title, itemCount, ref: builtin.id };
  }
  const board = findBoard(template);
  if (board?.isTemplate === true && live(board) && roleIn(board, auth) !== null) {
    return { title: board.title, itemCount: board.itemCount, ref: board.key };
  }
  return undefined;
}

function newBoard(auth: Authed, init: Partial<BoardRow> & { title: string }): BoardRow {
  const number = mockBoards.nextNumber;
  mockBoards.nextNumber += 1;
  const now = new Date().toISOString();
  const user = auth.session.userId;
  const board: BoardRow = {
    id: uuid(number),
    number,
    key: `B-${String(number)}`,
    description: '',
    ownerId: user,
    visibility: 'org',
    orgRole: 'editor',
    agentPolicy: 'review',
    dataClass: null,
    isTemplate: false,
    templateCategory: null,
    source: null,
    itemCount: 0,
    folderId: null,
    version: 1,
    createdAt: now,
    createdBy: user,
    updatedAt: now,
    updatedBy: user,
    archivedAt: null,
    deletedAt: null,
    members: new Map(),
    stars: new Set(),
    opened: new Map(),
    ...init,
  };
  mockBoards.boards.set(board.key, board);
  return board;
}

const folderNotFound = () => problem(404, 'not_found', 'Folder not found');
const nameClash = () => invalid('/name', 'A folder with this name exists.', 'duplicate');

/** A folder name of 1 to 80 characters after trimming, else the failure. */
function nameOf(value: unknown): string | Response {
  const name = typeof value === 'string' ? value.trim() : '';
  if (name === '') return invalid('/name', 'The name must have at least 1 character.', 'too_short');
  if (Array.from(name).length > FOLDER_NAME_MAX)
    return invalid('/name', 'The name must be at most 80 characters.', 'too_long');
  return name;
}

/** Whether another folder holds this name (names are unique ignoring case). */
function nameTaken(name: string, self: string | null): boolean {
  const lower = name.toLowerCase();
  return [...mockBoards.folders.values()].some(
    (f) => f.id !== self && f.name.toLowerCase() === lower,
  );
}

/** The `If-Match` (or `expected_version`) of a folder write that no longer matches, else nothing. */
function staleFolder(
  folder: FolderRow,
  request: Request,
  expected: unknown,
  auth: Authed,
): Response | undefined {
  const match =
    request.headers.get('If-Match') ??
    (typeof expected === 'number' ? `"${String(expected)}"` : null);
  if (match === null || match === `"${String(folder.version)}"`) return undefined;
  return problem(412, 'version_conflict', 'This changed since it was read', {
    current_version: folder.version,
    current: toFolder(folder, auth),
  });
}

/** The boards the caller can see in a folder: live, not archived, not templates. */
function folderCount(folder: FolderRow, auth: Authed): number {
  return [...mockBoards.boards.values()].filter(
    (b) =>
      b.folderId === folder.id &&
      live(b) &&
      b.archivedAt === null &&
      !b.isTemplate &&
      roleIn(b, auth) !== null,
  ).length;
}

function toFolder(folder: FolderRow, auth: Authed) {
  return {
    id: folder.id,
    name: folder.name,
    version: folder.version,
    board_count: folderCount(folder, auth),
    created_at: folder.createdAt,
    updated_at: folder.updatedAt,
  };
}

/** The folders by name (ignoring case), each with the caller's count. */
function foldersFor(auth: Authed) {
  return [...mockBoards.folders.values()]
    .sort((a, b) => {
      const x = a.name.toLowerCase();
      const y = b.name.toLowerCase();
      return x < y ? -1 : x > y ? 1 : a.id < b.id ? -1 : 1;
    })
    .map((f) => toFolder(f, auth));
}

const SHARING_FIELDS = ['visibility', 'org_role', 'agent_policy', 'data_class'];
const PATCH_FIELDS = ['title', 'description', 'expected_version', 'folder_id', ...SHARING_FIELDS];

export const boardHandlers: HttpHandler[] = [
  // The module's refs for the peek and the palette; every other ref falls through to the shell's.
  http.get<{ ref: string }>('/api/v1/refs/:ref', ({ params }) => {
    const auth = authenticate();
    if (auth instanceof Response) return undefined;
    const answer = resolveMockBoard(params.ref, auth.session.userId);
    return answer ? HttpResponse.json(answer, { headers: noStore }) : undefined;
  }),

  http.get('/api/v1/board-folders', async () => {
    const auth = await read();
    if (auth instanceof Response) return auth;
    if (roleOf(auth) === 'guest') return forbidden('Guests have no folders.');
    return HttpResponse.json({ items: foldersFor(auth) }, { headers: noStore });
  }),

  http.post('/api/v1/board-folders', ({ request }) =>
    write(request, { body: 'required' }, ({ auth, body }) => {
      if (roleOf(auth) === 'guest') return forbidden('Guests cannot create folders.');
      const unknown = Object.keys(body).find((k) => k !== 'name');
      if (unknown !== undefined) return invalid(`/${unknown}`, 'Unknown field.');
      const name = nameOf(body['name']);
      if (name instanceof Response) return name;
      if (nameTaken(name, null)) return nameClash();
      if (mockBoards.folders.size >= FOLDERS_MAX)
        return problem(409, 'conflict', 'Too many folders', {
          detail: 'A workspace holds at most 200 folders; delete one first.',
        });
      const now = new Date().toISOString();
      const folder: FolderRow = {
        id: folderUuid(mockBoards.nextFolder),
        name,
        version: 1,
        createdAt: now,
        updatedAt: now,
      };
      mockBoards.nextFolder += 1;
      mockBoards.folders.set(folder.id, folder);
      return HttpResponse.json(toFolder(folder, auth), {
        status: 201,
        headers: {
          ...noStore,
          ...etag(folder.version),
          Location: `/api/v1/board-folders/${folder.id}`,
        },
      });
    }),
  ),

  http.patch<{ id: string }>('/api/v1/board-folders/:id', ({ params, request }) =>
    write(request, { body: 'required' }, ({ auth, body }) => {
      if (roleOf(auth) === 'guest') return forbidden('Guests cannot rename folders.');
      const unknown = Object.keys(body).find((k) => k !== 'name' && k !== 'expected_version');
      if (unknown !== undefined) return invalid(`/${unknown}`, 'Unknown field.');
      const name = nameOf(body['name']);
      if (name instanceof Response) return name;
      const folder = mockBoards.folders.get(params.id);
      if (!folder) return folderNotFound();
      const stale = staleFolder(folder, request, body['expected_version'], auth);
      if (stale) return stale;
      if (nameTaken(name, folder.id)) return nameClash();
      if (folder.name !== name) {
        folder.name = name;
        folder.version += 1;
        folder.updatedAt = new Date().toISOString();
      }
      return HttpResponse.json(toFolder(folder, auth), {
        headers: { ...noStore, ...etag(folder.version) },
      });
    }),
  ),

  http.delete<{ id: string }>('/api/v1/board-folders/:id', ({ params, request }) =>
    write(request, { body: 'optional' }, ({ auth, request: req }) => {
      if (roleOf(auth) === 'guest') return forbidden('Guests cannot delete folders.');
      const folder = mockBoards.folders.get(params.id);
      if (!folder) return folderNotFound();
      const stale = staleFolder(folder, request, undefined, auth);
      if (stale) return stale;
      // Every board in the folder, trashed and archived ones too, is unfiled in the same step:
      // its version moves on (a stale If-Match is refused) and one `moved` event is sent for it.
      for (const board of mockBoards.boards.values()) {
        if (board.folderId !== folder.id) continue;
        board.folderId = null;
        touch(board, auth);
        changed(board, 'moved', 'updated', req);
      }
      mockBoards.folders.delete(folder.id);
      return new HttpResponse(null, { status: 204 });
    }),
  ),

  http.get('/api/v1/board-templates', async ({ request }) => {
    const auth = await read();
    if (auth instanceof Response) return auth;
    if (roleOf(auth) === 'guest') return notFound();
    const kind = new URL(request.url).searchParams.get('kind') ?? 'board';
    if (kind !== 'board' && kind !== 'frame') {
      return invalid('/kind', 'The kind is board or frame.');
    }
    return HttpResponse.json({ items: templatesFor(auth, kind) }, { headers: noStore });
  }),

  // The portable JSON of a company template, for a client to paste (BD7c2). Needs read access to
  // the template board; a built-in id or a board that is not a template is 404.
  http.get<{ key: string }>('/api/v1/board-templates/:key/items', async ({ params }) => {
    const auth = await read();
    if (auth instanceof Response) return auth;
    const board = findBoard(params.key);
    if (!board || !board.isTemplate || !live(board) || roleIn(board, auth) === null) {
      return notFound();
    }
    const document: PortableBoard = board.templateItems ?? {
      format: PORTABLE_FORMAT,
      version: PORTABLE_VERSION,
      items: [],
    };
    return HttpResponse.json(document, { headers: noStore });
  }),

  http.get('/api/v1/boards', async ({ request }) => {
    const auth = await read();
    if (auth instanceof Response) return auth;
    const params = listParams(request, [
      'filter',
      'sort',
      'q',
      'folder',
      'limit',
      'cursor',
      'project',
    ]);
    if (params instanceof Response) return params;
    const rows = listFor(auth, params);
    return rows instanceof Response ? rows : pageOf(rows, params, auth);
  }),

  http.post('/api/v1/boards', ({ request }) =>
    write(request, { body: 'optional' }, ({ auth, body, request: req }) => {
      if (roleOf(auth) === 'guest') return forbidden('Guests cannot create boards.');
      const unknown = Object.keys(body).filter(
        (k) => !['title', 'description', 'visibility', 'org_role', 'template'].includes(k),
      );
      if (unknown.length > 0) return invalid(`/${unknown[0] ?? ''}`, 'Unknown field.');
      if (body['title'] !== undefined) {
        const bad = titleProblem(body['title']);
        if (bad) return bad;
      }
      if (body['description'] !== undefined) {
        const bad = descriptionProblem(body['description']);
        if (bad) return bad;
      }
      if (body['visibility'] !== undefined && !VISIBILITIES.includes(textOf(body['visibility'])))
        return invalid('/visibility', 'Use org or restricted.');
      if (body['org_role'] !== undefined && !ORG_ROLES.includes(textOf(body['org_role'])))
        return invalid('/org_role', 'Use viewer, commenter or editor.');
      let start: ReturnType<typeof templateStart>;
      if (body['template'] !== undefined) {
        start =
          typeof body['template'] === 'string' ? templateStart(body['template'], auth) : undefined;
        if (!start) return invalid('/template', 'Unknown template.', 'unknown_template');
      }
      const title =
        typeof body['title'] === 'string'
          ? body['title'].trim()
          : (start?.title ?? 'Untitled board');
      const board = newBoard(auth, {
        title,
        description: typeof body['description'] === 'string' ? body['description'] : '',
        ...(body['visibility'] === undefined
          ? {}
          : { visibility: body['visibility'] as BoardRow['visibility'] }),
        ...(body['org_role'] === undefined ? {} : { orgRole: body['org_role'] as Role }),
        ...(start
          ? { itemCount: start.itemCount, source: { kind: 'template', ref: start.ref } }
          : {}),
      });
      changed(board, 'created', 'created', req);
      return respond(board, auth, 201, { Location: `/api/v1/boards/${board.key}` });
    }),
  ),

  http.get<{ key: string }>('/api/v1/boards/:key', async ({ params }) => {
    const auth = await read();
    if (auth instanceof Response) return auth;
    const board = readable(auth, params.key, { trashed: true });
    if (board instanceof Response) return board;
    // A trashed board is read only by the people who may restore it.
    if (!live(board) && board.ownerId !== auth.session.userId) return notFound();
    return respond(board, auth);
  }),

  http.patch<{ key: string }>('/api/v1/boards/:key', ({ params, request }) =>
    write(request, { body: 'required' }, ({ auth, body, request: req }) => {
      const board = readable(auth, params.key);
      if (board instanceof Response) return board;
      const role = roleIn(board, auth);
      const fields = Object.keys(body);
      const unknown = fields.find((k) => !PATCH_FIELDS.includes(k));
      if (unknown !== undefined) return invalid(`/${unknown}`, 'Unknown field.');
      if (fields.some((k) => SHARING_FIELDS.includes(k)) && role !== 'owner')
        return forbidden('Only the owner changes who can see or reach the board.');
      if (!atLeast(role, 'editor')) return forbidden('You can read this board but not change it.');
      const expected = body['expected_version'];
      const match =
        request.headers.get('If-Match') ??
        (typeof expected === 'number' ? `"${String(expected)}"` : null);
      if (match !== null && match !== `"${String(board.version)}"`) {
        return problem(412, 'version_conflict', 'This changed since it was read', {
          current_version: board.version,
          current: toRecord(board, auth),
        });
      }
      if (body['title'] !== undefined) {
        const bad = titleProblem(body['title']);
        if (bad) return bad;
      }
      if (body['description'] !== undefined) {
        const bad = descriptionProblem(body['description']);
        if (bad) return bad;
      }
      if (body['visibility'] !== undefined && !VISIBILITIES.includes(textOf(body['visibility'])))
        return invalid('/visibility', 'Use org or restricted.');
      if (body['org_role'] !== undefined && !ORG_ROLES.includes(textOf(body['org_role'])))
        return invalid('/org_role', 'Use viewer, commenter or editor.');
      if (
        body['agent_policy'] !== undefined &&
        !AGENT_POLICIES.includes(textOf(body['agent_policy']))
      )
        return invalid('/agent_policy', 'Use direct, review or read_only.');
      // `folder_id`: a folder id files the board, `null` takes it out; an unknown folder is a field
      // error like the backend's, and the folder it already has changes nothing.
      const target = body['folder_id'];
      if (target !== undefined && target !== null) {
        if (typeof target !== 'string' || !mockBoards.folders.has(target))
          return invalid('/folder_id', 'There is no such folder.', 'not_found');
      }
      const moving = target !== undefined && target !== board.folderId;
      const others = fields.some((k) => k !== 'folder_id' && k !== 'expected_version');
      if (!moving && !others) return respond(board, auth);
      if (typeof body['title'] === 'string') board.title = body['title'].trim();
      if (typeof body['description'] === 'string') board.description = body['description'];
      if (body['visibility'] !== undefined)
        board.visibility = body['visibility'] as BoardRow['visibility'];
      if (body['org_role'] !== undefined) board.orgRole = body['org_role'] as Role;
      if (body['agent_policy'] !== undefined) board.agentPolicy = textOf(body['agent_policy']);
      if (body['data_class'] !== undefined)
        board.dataClass = typeof body['data_class'] === 'string' ? body['data_class'] : null;
      if (moving) board.folderId = target;
      touch(board, auth);
      // A folder-only patch emits `moved`, not `updated`; its payload is `{from_folder, to_folder}`.
      if (moving) changed(board, 'moved', 'updated', req);
      if (others) changed(board, 'updated', 'updated', req);
      return respond(board, auth);
    }),
  ),

  http.delete<{ key: string }>('/api/v1/boards/:key', ({ params, request }) =>
    write(request, { body: 'optional' }, ({ auth, request: req }) => {
      const board = readable(auth, params.key);
      if (board instanceof Response) return board;
      if (roleIn(board, auth) !== 'owner') return forbidden('Only the owner trashes a board.');
      board.deletedAt = new Date().toISOString();
      touch(board, auth);
      changed(board, 'deleted', 'deleted', req);
      return new HttpResponse(null, { status: 204 });
    }),
  ),

  http.post<{ key: string }>('/api/v1/boards/:key\\:archive', ({ params, request }) =>
    write(request, { body: 'optional' }, ({ auth, request: req }) => {
      const board = readable(auth, params.key);
      if (board instanceof Response) return board;
      if (roleIn(board, auth) !== 'owner') return forbidden('Only the owner archives a board.');
      board.archivedAt = board.archivedAt ?? new Date().toISOString();
      touch(board, auth);
      changed(board, 'updated', 'updated', req);
      return respond(board, auth);
    }),
  ),

  http.post<{ key: string }>('/api/v1/boards/:key\\:unarchive', ({ params, request }) =>
    write(request, { body: 'optional' }, ({ auth, request: req }) => {
      const board = readable(auth, params.key);
      if (board instanceof Response) return board;
      if (roleIn(board, auth) !== 'owner') return forbidden('Only the owner unarchives a board.');
      board.archivedAt = null;
      touch(board, auth);
      changed(board, 'updated', 'updated', req);
      return respond(board, auth);
    }),
  ),

  http.post<{ key: string }>('/api/v1/boards/:key\\:restore', ({ params, request }) =>
    write(request, { body: 'optional' }, ({ auth, request: req }) => {
      const board = readable(auth, params.key, { trashed: true });
      if (board instanceof Response) return board;
      if (board.ownerId !== auth.session.userId) return forbidden('Only the owner restores it.');
      board.deletedAt = null;
      touch(board, auth);
      changed(board, 'created', 'created', req);
      return respond(board, auth);
    }),
  ),

  http.post<{ key: string }>('/api/v1/boards/:key/link-preview', ({ params, request }) =>
    write(request, { body: 'required' }, ({ auth, body }) => {
      const board = readable(auth, params.key);
      if (board instanceof Response) return board;
      const role = roleIn(board, auth);
      if (role === 'viewer' || role === 'commenter') {
        return forbidden('Editing needs the editor role.');
      }
      const url = typeof body['url'] === 'string' ? body['url'] : '';
      let host = '';
      try {
        host = new URL(url).hostname;
      } catch {
        return problem(422, 'validation_failed', 'Invalid request', { detail: 'Not a link.' });
      }
      return HttpResponse.json({
        url,
        title: 'Example page',
        description: 'A fictional preview from the mock server.',
        site: host,
        status: 'loaded',
      });
    }),
  ),

  http.post<{ key: string }>('/api/v1/boards/:key\\:duplicate', ({ params, request }) =>
    write(request, { body: 'optional' }, ({ auth, body, request: req }) => {
      const source = readable(auth, params.key);
      if (source instanceof Response) return source;
      if (roleOf(auth) === 'guest') return forbidden('Guests cannot create boards.');
      if (body['title'] !== undefined) {
        const bad = titleProblem(body['title']);
        if (bad) return bad;
      }
      const copy = newBoard(auth, {
        title: typeof body['title'] === 'string' ? body['title'].trim() : `Copy of ${source.title}`,
        description: source.description,
        itemCount: source.itemCount,
        source: { kind: 'copy', ref: source.key },
      });
      changed(copy, 'created', 'created', req);
      return respond(copy, auth, 201, { Location: `/api/v1/boards/${copy.key}` });
    }),
  ),

  http.post<{ key: string }>('/api/v1/boards/:key\\:saveAsTemplate', ({ params, request }) =>
    write(request, { body: 'optional' }, ({ auth, body, request: req }) => {
      const source = readable(auth, params.key);
      if (source instanceof Response) return source;
      if (roleIn(source, auth) !== 'owner') return forbidden('Only the owner saves a template.');
      const unknown = Object.keys(body).find(
        (k) => !['title', 'description', 'category'].includes(k),
      );
      if (unknown !== undefined) return invalid(`/${unknown}`, 'Unknown field.');
      if (body['title'] !== undefined) {
        const bad = titleProblem(body['title']);
        if (bad) return bad;
      }
      if (body['description'] !== undefined) {
        const bad = descriptionProblem(body['description']);
        if (bad) return bad;
      }
      const template = newBoard(auth, {
        title: typeof body['title'] === 'string' ? body['title'].trim() : source.title,
        description:
          typeof body['description'] === 'string' ? body['description'] : source.description,
        itemCount: source.itemCount,
        isTemplate: true,
        templateCategory: typeof body['category'] === 'string' ? body['category'] : 'Company',
        source: { kind: 'copy', ref: source.key },
      });
      changed(template, 'created', 'created', req);
      return respond(template, auth, 201, { Location: `/api/v1/boards/${template.key}` });
    }),
  ),

  // A frame template (BD7c2). The mock has no view of the live document, so the template holds a
  // small fictional frame with two stickies under the title it is saved with.
  http.post<{ key: string }>('/api/v1/boards/:key\\:saveFrameAsTemplate', ({ params, request }) =>
    write(request, { body: 'required' }, ({ auth, body, request: req }) => {
      const source = readable(auth, params.key);
      if (source instanceof Response) return source;
      const role = roleIn(source, auth);
      if (role !== 'owner' && role !== 'editor') {
        return forbidden('Only an editor saves a frame template.');
      }
      const unknown = Object.keys(body).find(
        (k) => !['frame_id', 'title', 'description', 'category'].includes(k),
      );
      if (unknown !== undefined) return invalid(`/${unknown}`, 'Unknown field.');
      if (typeof body['frame_id'] !== 'string' || body['frame_id'] === '') {
        return invalid('/frame_id', 'The frame is required.');
      }
      if (body['title'] !== undefined) {
        const bad = titleProblem(body['title']);
        if (bad) return bad;
      }
      if (body['description'] !== undefined) {
        const bad = descriptionProblem(body['description']);
        if (bad) return bad;
      }
      const title = typeof body['title'] === 'string' ? body['title'].trim() : 'Frame';
      const template = newBoard(auth, {
        title,
        description:
          typeof body['description'] === 'string' ? body['description'] : source.description,
        itemCount: 3,
        isTemplate: true,
        templateKind: 'frame',
        templateItems: sampleFrame(title),
        templateCategory: typeof body['category'] === 'string' ? body['category'] : 'Company',
        source: { kind: 'copy', ref: source.key },
      });
      changed(template, 'created', 'created', req);
      return respond(template, auth, 201, { Location: `/api/v1/boards/${template.key}` });
    }),
  ),

  http.post<{ key: string }>('/api/v1/boards/:key\\:opened', ({ params, request }) =>
    write(request, { body: 'optional' }, ({ auth }) => {
      const board = readable(auth, params.key);
      if (board instanceof Response) return board;
      board.opened.set(auth.session.userId, new Date().toISOString());
      return new HttpResponse(null, { status: 204 });
    }),
  ),

  http.post<{ key: string }>('/api/v1/boards/:key\\:star', ({ params, request }) =>
    write(request, { body: 'optional' }, ({ auth, request: req }) => {
      const board = readable(auth, params.key);
      if (board instanceof Response) return board;
      board.stars.add(auth.session.userId);
      commitChange([`entity:${board.key}`, 'collection:boards'], {
        ref: board.key,
        event_type: 'boards.board.starred',
        op: 'updated',
        version: board.version,
        ...(req.headers.get('Idempotency-Key') === null
          ? {}
          : { client_key: req.headers.get('Idempotency-Key') }),
      });
      return new HttpResponse(null, { status: 204 });
    }),
  ),

  http.post<{ key: string }>('/api/v1/boards/:key\\:unstar', ({ params, request }) =>
    write(request, { body: 'optional' }, ({ auth }) => {
      const board = readable(auth, params.key);
      if (board instanceof Response) return board;
      board.stars.delete(auth.session.userId);
      return new HttpResponse(null, { status: 204 });
    }),
  ),

  // Sets the thumbnail: editors only; the version and the edit time stay as they are.
  http.post<{ key: string }>('/api/v1/boards/:key\\:setThumbnail', ({ params, request }) =>
    write(request, { body: 'required' }, ({ auth, body }) => {
      const board = readable(auth, params.key);
      if (board instanceof Response) return board;
      if (!atLeast(roleIn(board, auth), 'editor'))
        return forbidden('You can read this board but not change it.');
      const fileId = body['file_id'];
      if (typeof fileId !== 'string' || fileId.trim() === '')
        return invalid('/file_id', 'Give the id of an uploaded file.');
      board.thumbnailFileId = fileId;
      return respond(board, auth);
    }),
  ),

  http.get<{ key: string }>('/api/v1/boards/:key/members', async ({ params }) => {
    const auth = await read();
    if (auth instanceof Response) return auth;
    const board = readable(auth, params.key);
    if (board instanceof Response) return board;
    const items = [
      {
        principal: board.ownerId,
        role: 'owner',
        created_at: board.createdAt,
        created_by: board.createdBy,
      },
      ...[...board.members].map(([principal, role]) => ({
        principal,
        role,
        created_at: board.updatedAt,
        created_by: board.ownerId,
      })),
    ];
    return HttpResponse.json({ items }, { headers: noStore });
  }),

  http.post<{ key: string }>('/api/v1/boards/:key/members', ({ params, request }) =>
    write(request, { body: 'required' }, ({ auth, body }) => {
      const board = readable(auth, params.key);
      if (board instanceof Response) return board;
      if (roleIn(board, auth) !== 'owner') return forbidden('Only the owner shares the board.');
      const principal = body['principal'];
      if (typeof principal !== 'string' || !MOCK_USERS.some((u) => u.user.id === principal))
        return invalid('/principal', 'This person does not exist.');
      if (typeof body['role'] !== 'string' || !ORG_ROLES.includes(body['role']))
        return invalid('/role', 'Use viewer, commenter or editor.');
      if (principal === board.ownerId || board.members.has(principal))
        return problem(409, 'conflict', 'Already a member');
      board.members.set(principal, body['role'] as Role);
      return HttpResponse.json(
        {
          principal,
          role: body['role'],
          created_at: new Date().toISOString(),
          created_by: auth.session.userId,
        },
        { status: 201, headers: noStore },
      );
    }),
  ),

  http.patch<{ key: string; principal: string }>(
    '/api/v1/boards/:key/members/:principal',
    ({ params, request }) =>
      write(request, { body: 'required' }, ({ auth, body }) => {
        const board = readable(auth, params.key);
        if (board instanceof Response) return board;
        if (roleIn(board, auth) !== 'owner') return forbidden('Only the owner shares the board.');
        if (!board.members.has(params.principal)) return notFound();
        if (typeof body['role'] !== 'string' || !ORG_ROLES.includes(body['role']))
          return invalid('/role', 'Use viewer, commenter or editor.');
        board.members.set(params.principal, body['role'] as Role);
        return HttpResponse.json(
          {
            principal: params.principal,
            role: body['role'],
            created_at: board.updatedAt,
            created_by: board.ownerId,
          },
          { headers: noStore },
        );
      }),
  ),

  http.delete<{ key: string; principal: string }>(
    '/api/v1/boards/:key/members/:principal',
    ({ params, request }) =>
      write(request, { body: 'optional' }, ({ auth }) => {
        const board = readable(auth, params.key);
        if (board instanceof Response) return board;
        if (roleIn(board, auth) !== 'owner') return forbidden('Only the owner shares the board.');
        if (!board.members.delete(params.principal)) return notFound();
        return new HttpResponse(null, { status: 204 });
      }),
  ),
];
