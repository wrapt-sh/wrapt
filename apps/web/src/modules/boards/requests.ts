import { newIdempotencyKey, unwrap } from '@wrapt/api-client/query';
import type { PortableBoard } from '@wrapt/board-engine';
import type { QueryFunctionContext } from '@tanstack/react-query';
import {
  auxQueryOptions,
  currentProjectSlug,
  listQueryOptions,
  moduleRequest,
  type HttpMethod,
  type PlatformPath,
  type RequestOptions,
} from '@/shell/sdk';
import type {
  AddBoardMember,
  BoardFolder,
  BoardFolderList,
  BoardListQuery,
  BoardMember,
  BoardMemberList,
  BoardPage,
  BoardPatch,
  BoardRecord,
  BoardRole,
  BoardTemplateList,
  CreateBoard,
  CreateBoardFolderBody,
  DuplicateBoard,
  LinkPreviewResult,
  SaveAsTemplateBody,
  SaveFrameTemplateBody,
} from './types';

/*
 * Every request goes through the SDK's `moduleRequest` (the shell's transport: `Harness-Client`,
 * the CSRF header, an `Idempotency-Key` on writes, the shared 401 handling). The paths are the
 * routes of `crates/modules/boards/impl/src/http.rs`; `{key}` is a board key (`B-12`).
 */

export { boardQuery } from './api';

const BOARDS = '/api/v1/boards' satisfies PlatformPath;
const BOARD = '/api/v1/boards/{key}' satisfies PlatformPath;
const MEMBERS = '/api/v1/boards/{key}/members' satisfies PlatformPath;
const MEMBER = '/api/v1/boards/{key}/members/{principal}' satisfies PlatformPath;
const TEMPLATES = '/api/v1/board-templates' satisfies PlatformPath;
const TEMPLATE_ITEMS = '/api/v1/board-templates/{key}/items' satisfies PlatformPath;
const FOLDERS = '/api/v1/board-folders' satisfies PlatformPath;
const FOLDER = '/api/v1/board-folders/{id}' satisfies PlatformPath;
const COMMANDS = {
  star: '/api/v1/boards/{key}:star',
  unstar: '/api/v1/boards/{key}:unstar',
  saveAsTemplate: '/api/v1/boards/{key}:saveAsTemplate',
  saveFrameAsTemplate: '/api/v1/boards/{key}:saveFrameAsTemplate',
  archive: '/api/v1/boards/{key}:archive',
  unarchive: '/api/v1/boards/{key}:unarchive',
  restore: '/api/v1/boards/{key}:restore',
  duplicate: '/api/v1/boards/{key}:duplicate',
  opened: '/api/v1/boards/{key}:opened',
} as const satisfies Record<string, PlatformPath>;

/** One request, a failure thrown as the data layer's `ApiError`. */
async function send<T>(
  method: HttpMethod,
  path: PlatformPath,
  options: RequestOptions,
): Promise<T> {
  return unwrap(await moduleRequest<T>(method, path, options));
}

/** Boards per page of the list screen; "Load more" reads the next page by cursor. */
export const LIST_LIMIT = 50;

/*
 * The list is in collection `boards`, so `collection:boards` realtime changes refetch it; the
 * filter, sort and search tell lists apart in the key.
 */

/** `GET /api/v1/boards?filter&sort&q&limit&cursor`. An empty search and no cursor are not sent. */
export function listBoards(
  query: BoardListQuery,
  signal?: AbortSignal,
  cursor?: string | null,
  project?: string,
) {
  const q = query.q.trim();
  return moduleRequest<BoardPage>('GET', BOARDS, {
    query: {
      // The current project's boards (PRD-14); absent while the shell knows no project.
      ...(project === undefined ? {} : { project }),
      filter: query.filter,
      sort: query.sort,
      q: q === '' ? undefined : q,
      folder: query.folder,
      limit: LIST_LIMIT,
      ...(cursor == null ? {} : { cursor }),
    },
    signal,
  });
}

/**
 * The list screen's infinite query: key `['boards', 'list', 'boards', { filter, sort, q }]`, one
 * cursor page at a time (`useInfiniteQuery`), so a long list loses nothing.
 */
export function boardsQuery(query: BoardListQuery, project?: string) {
  const page = (cursor: string | null) =>
    listQueryOptions<BoardPage>({
      module: 'boards',
      collection: 'boards',
      params: {
        filter: query.filter,
        sort: query.sort,
        q: query.q.trim(),
        // Only a folder choice enters the key, so the lists of every other screen keep theirs.
        ...(query.folder === undefined ? {} : { folder: query.folder }),
        // A project switch is another list.
        ...(project === undefined ? {} : { project }),
      },
      fetch: (signal) => listBoards(query, signal, cursor, project),
    });
  return {
    queryKey: page(null).queryKey,
    initialPageParam: null as string | null,
    queryFn: (context: QueryFunctionContext<readonly unknown[], string | null>) =>
      page(context.pageParam).queryFn(context),
    getNextPageParam: (last: BoardPage) => last.next_cursor ?? undefined,
  };
}

/** How long a template catalogue is served without a read: other sessions' changes reach it by this. */
const TEMPLATES_STALE_MS = 600_000;

/** `['boards', 'aux', 'templates']`: `GET /api/v1/board-templates` (built-in first, then company). */
export const templatesQuery = () => ({
  ...auxQueryOptions<BoardTemplateList>({
    module: 'boards',
    name: 'templates',
    fetch: (signal) => moduleRequest<BoardTemplateList>('GET', TEMPLATES, { signal }),
  }),
  // PF-08: refreshed by an explicit invalidation (`invalidation.ts`) and, for another session's
  // change (the catalogue has no realtime topic), after ten minutes or on focus.
  staleTime: TEMPLATES_STALE_MS,
});

/**
 * `['boards', 'aux', 'frame-templates']`: `GET /api/v1/board-templates?kind=frame`, the company
 * frame templates the caller can see (the picker's default `kind=board` leaves them out).
 */
export const frameTemplatesQuery = () => ({
  ...auxQueryOptions<BoardTemplateList>({
    module: 'boards',
    name: 'frame-templates',
    fetch: (signal) =>
      moduleRequest<BoardTemplateList>('GET', TEMPLATES, { query: { kind: 'frame' }, signal }),
  }),
  staleTime: TEMPLATES_STALE_MS,
});

/** `['boards', 'aux', 'folders']`: `GET /api/v1/board-folders` (by name, with the visible counts). */
export const foldersQuery = (project?: string) =>
  auxQueryOptions<BoardFolderList>({
    module: 'boards',
    name: 'folders',
    // The current project's folders (PRD-14; the server asks for it from a caller with several
    // projects). A project switch is another list, so the slug is in the key.
    ...(project === undefined ? {} : { params: project }),
    fetch: (signal) =>
      moduleRequest<BoardFolderList>('GET', FOLDERS, {
        ...(project === undefined ? {} : { query: { project } }),
        signal,
      }),
  });

/** `['boards', 'aux', 'members', ref]`: `GET /api/v1/boards/{key}/members` (the owner first). */
export const membersQuery = (ref: string) =>
  auxQueryOptions<BoardMemberList>({
    module: 'boards',
    name: 'members',
    params: ref,
    fetch: (signal) =>
      moduleRequest<BoardMemberList>('GET', MEMBERS, { pathParams: { key: ref }, signal }),
  });

/** `POST /api/v1/boards`; one `Idempotency-Key` per user action. */
export function createBoard(
  body: CreateBoard,
  idempotencyKey: string = newIdempotencyKey(),
): Promise<BoardRecord> {
  // The board is made in the current project (`project` is the slug; absent: the server's default).
  const project = currentProjectSlug();
  return send<BoardRecord>('POST', BOARDS, {
    body: project === undefined ? body : { ...body, project },
    idempotencyKey,
  });
}

/**
 * `PATCH /api/v1/boards/{key}` (merge-patch) for `useOptimisticPatch`. `ifMatch` is the version
 * read, such as `"3"`; the server also takes the patch without it.
 */
export const patchBoard = (
  ref: string,
  body: BoardPatch | Record<string, unknown>,
  idempotencyKey: string,
  ifMatch?: string,
) =>
  moduleRequest<BoardRecord>('PATCH', BOARD, {
    pathParams: { key: ref },
    body,
    idempotencyKey,
    ...(ifMatch === undefined ? {} : { ifMatch }),
  });

/** `DELETE /api/v1/boards/{key}`: the board goes to the trash (30 days). */
export async function trashBoard(
  ref: string,
  idempotencyKey: string = newIdempotencyKey(),
): Promise<void> {
  await send<undefined>('DELETE', BOARD, { pathParams: { key: ref }, idempotencyKey });
}

/** `POST /api/v1/boards/{key}:archive`, `:unarchive` or `:restore`. */
export function boardLifecycle(
  action: 'archive' | 'unarchive' | 'restore',
  ref: string,
  idempotencyKey: string = newIdempotencyKey(),
): Promise<BoardRecord> {
  return send<BoardRecord>('POST', COMMANDS[action], { pathParams: { key: ref }, idempotencyKey });
}

/** `POST /api/v1/boards/{key}:duplicate`: the copy (201). */
export function duplicateBoard(
  ref: string,
  body: DuplicateBoard = {},
  idempotencyKey: string = newIdempotencyKey(),
): Promise<BoardRecord> {
  return send<BoardRecord>('POST', COMMANDS.duplicate, {
    pathParams: { key: ref },
    body,
    idempotencyKey,
  });
}

/** `POST /api/v1/boards/{key}:saveAsTemplate`: the new template board (201). */
export function saveAsTemplate(
  ref: string,
  body: SaveAsTemplateBody = {},
  idempotencyKey: string = newIdempotencyKey(),
): Promise<BoardRecord> {
  return send<BoardRecord>('POST', COMMANDS.saveAsTemplate, {
    pathParams: { key: ref },
    body,
    idempotencyKey,
  });
}

/** `POST /api/v1/boards/{key}:saveFrameAsTemplate`: the new frame template board (201). */
export function saveFrameAsTemplate(
  ref: string,
  body: SaveFrameTemplateBody,
  idempotencyKey: string = newIdempotencyKey(),
): Promise<BoardRecord> {
  return send<BoardRecord>('POST', COMMANDS.saveFrameAsTemplate, {
    pathParams: { key: ref },
    body,
    idempotencyKey,
  });
}

/**
 * `GET /api/v1/board-templates/{key}/items`: the portable board JSON of a company template, which
 * the board pastes to use a frame template (new ids, one undo step).
 */
export function getTemplateItems(key: string, signal?: AbortSignal): Promise<PortableBoard> {
  return send<PortableBoard>('GET', TEMPLATE_ITEMS, { pathParams: { key }, signal });
}

/**
 * `POST /api/v1/boards/{key}/link-preview`: the title, description and site name of a link, read
 * by the server (needs edit access). Only a deliberate human action asks for it, never rendering.
 * The path is not in the generated client yet (`openapi:gen` adds it), hence the widening cast.
 */
export function linkPreview(
  boardKey: string,
  url: string,
  idempotencyKey: string = newIdempotencyKey(),
): Promise<LinkPreviewResult> {
  const path = '/api/v1/boards/{key}/link-preview' satisfies PlatformPath;
  return send<LinkPreviewResult>('POST', path, {
    pathParams: { key: boardKey },
    body: { url },
    idempotencyKey,
  });
}

/** `POST /api/v1/boards/{key}:opened`: records that the caller opened the board (204). */
export async function markOpened(
  ref: string,
  idempotencyKey: string = newIdempotencyKey(),
): Promise<void> {
  await send<undefined>('POST', COMMANDS.opened, { pathParams: { key: ref }, idempotencyKey });
}

/** `POST /api/v1/boards/{key}:star` or `:unstar`, both 204. */
export async function setStar(
  ref: string,
  starred: boolean,
  idempotencyKey: string = newIdempotencyKey(),
): Promise<void> {
  const path = starred ? COMMANDS.star : COMMANDS.unstar;
  await send<undefined>('POST', path, { pathParams: { key: ref }, idempotencyKey });
}

/** `POST /api/v1/boards/{key}/members` (201). */
export function addMember(
  ref: string,
  body: AddBoardMember,
  idempotencyKey: string = newIdempotencyKey(),
): Promise<BoardMember> {
  return send<BoardMember>('POST', MEMBERS, { pathParams: { key: ref }, body, idempotencyKey });
}

/** `PATCH /api/v1/boards/{key}/members/{principal}`. */
export function setMemberRole(
  ref: string,
  principal: string,
  role: BoardRole,
  idempotencyKey: string = newIdempotencyKey(),
): Promise<BoardMember> {
  return send<BoardMember>('PATCH', MEMBER, {
    pathParams: { key: ref, principal },
    body: { role },
    idempotencyKey,
  });
}

/** `DELETE /api/v1/boards/{key}/members/{principal}` (204). */
export async function removeMember(
  ref: string,
  principal: string,
  idempotencyKey: string = newIdempotencyKey(),
): Promise<void> {
  await send<undefined>('DELETE', MEMBER, { pathParams: { key: ref, principal }, idempotencyKey });
}

/** `If-Match` of a version read, such as `"3"`. */
export const ifMatchOf = (version: number): string => `"${String(version)}"`;

/** `POST /api/v1/board-folders` (201): a workspace folder, 1 to 80 characters, unique ignoring case. */
export function createFolder(
  name: string,
  idempotencyKey: string = newIdempotencyKey(),
): Promise<BoardFolder> {
  const project = currentProjectSlug();
  const body: CreateBoardFolderBody = { name };
  return send<BoardFolder>('POST', FOLDERS, {
    body: project === undefined ? body : { ...body, project },
    idempotencyKey,
  });
}

/** `PATCH /api/v1/board-folders/{id}`: the new name, with the version read as `If-Match`. */
export function renameFolder(
  folder: Pick<BoardFolder, 'id' | 'version'>,
  name: string,
  idempotencyKey: string = newIdempotencyKey(),
): Promise<BoardFolder> {
  return send<BoardFolder>('PATCH', FOLDER, {
    pathParams: { id: folder.id },
    body: { name },
    idempotencyKey,
    ifMatch: ifMatchOf(folder.version),
  });
}

/** `DELETE /api/v1/board-folders/{id}` (204): its boards go to "No folder". */
export async function deleteFolder(
  folder: Pick<BoardFolder, 'id' | 'version'>,
  idempotencyKey: string = newIdempotencyKey(),
): Promise<void> {
  await send<undefined>('DELETE', FOLDER, {
    pathParams: { id: folder.id },
    idempotencyKey,
    ifMatch: ifMatchOf(folder.version),
  });
}

/**
 * Files a board in a folder, or takes it out with `null`, by `PATCH /api/v1/boards/{key}`
 * (`folder_id`), with the version read as `If-Match`. Needs the editor role.
 */
export function moveBoard(
  board: Pick<BoardRecord, 'key' | 'version'>,
  folderId: string | null,
  idempotencyKey: string = newIdempotencyKey(),
): Promise<BoardRecord> {
  return send<BoardRecord>('PATCH', BOARD, {
    pathParams: { key: board.key },
    body: { folder_id: folderId },
    idempotencyKey,
    ifMatch: ifMatchOf(board.version),
  });
}
