import { newIdempotencyKey, unwrap } from '@wrapt/api-client/query';
import { auxQueryOptions, currentProjectSlug, listQueryOptions, moduleRequest } from '@/shell/sdk';
import type {
  AddShare,
  AgentEditList,
  CreateNote,
  CreateSpaceBody,
  EditRevertResult,
  MoveNote,
  Note,
  NoteContent,
  NoteList,
  NotePatch,
  NoteShare,
  NoteShares,
  OpenedList,
  OpenedPage,
  SharedList,
  SharedNode,
  ShareRole,
  Space,
  SpaceList,
  TrashList,
  TreeList,
  TreeNode,
  VisitList,
} from './types';

/*
 * Every request goes through the SDK's `moduleRequest`: the shell's own transport (`Harness-Client`,
 * the CSRF header, an `Idempotency-Key` on writes, the shared 401 handling). People's writes carry
 * no `If-Match` (WK2a D11: scalar fields, last writer wins per field, ADR-0021 section 3).
 */

export { noteQuery } from './api';

/*
 * ADR-0112: with isolation on the server wants `project` (the slug) on the project-scoped Notes
 * endpoints. Each request reads the current project once, so its key and its query agree, and the
 * slug is in the list keys so another project's cache is never shown. Without a project
 * (isolation off) nothing is sent and the keys are as they were.
 */
const scopeOf = (project: string | undefined): { project?: string } =>
  project === undefined ? {} : { project };

/*
 * The lists are in collection `notes`, so `collection:notes` realtime changes refetch them all;
 * `view` and `space` tell them apart in the key.
 */

/** `GET /api/v1/notes/spaces`: the spaces the caller sees, in the server's order. */
export const spacesQuery = () => {
  const project = currentProjectSlug();
  return listQueryOptions<SpaceList>({
    module: 'notes',
    collection: 'notes',
    params: { view: 'spaces', ...scopeOf(project) },
    fetch: (signal) =>
      moduleRequest<SpaceList>('GET', '/api/v1/notes/spaces', {
        query: scopeOf(project),
        signal,
      }),
  });
};

/**
 * The tree as it is cached: each page sits in `{ node }`, so the rows have no `key` or `ref` of
 * their own. A list row with a ref is a copy of that entity in the data layer's ledger, and a full
 * page fetch (a `Note`) would replace it, dropping `rank` and `child_count` and reordering the tree.
 * The wrapper keeps the tree out of that path; `treeQuery` selects
 * the plain nodes back.
 */
export interface TreeSnapshot {
  items: { node: TreeNode }[];
}

/** Wraps the nodes for the cache (the form `treeQuery` stores). */
export const toTreeSnapshot = (items: readonly TreeNode[]): TreeSnapshot => ({
  items: items.map((node) => ({ node })),
});

/** `GET /api/v1/notes/spaces/{id}/tree`: the live pages of one space. */
export const treeQuery = (spaceId: string) => {
  const project = currentProjectSlug();
  const options = listQueryOptions<TreeSnapshot>({
    module: 'notes',
    collection: 'notes',
    params: { view: 'tree', space: spaceId, ...scopeOf(project) },
    fetch: async (signal) => {
      const result = await moduleRequest<TreeList>('GET', '/api/v1/notes/spaces/{id}/tree', {
        pathParams: { id: spaceId },
        query: scopeOf(project),
        signal,
      });
      return result.data === undefined
        ? { ...result, data: undefined }
        : { ...result, data: toTreeSnapshot(result.data.items) };
    },
  });
  return {
    ...options,
    select: (snapshot: TreeSnapshot): TreeList => ({ items: snapshot.items.map((e) => e.node) }),
  };
};

/**
 * `GET /api/v1/notes/shared`: the pages shared with the person that no space gives her, and her own
 * private pages that she shared. In collection `notes`; each page sits in `{ node }`, as the tree's.
 */
export const sharedQuery = () => {
  const project = currentProjectSlug();
  return {
    ...listQueryOptions<{ items: { node: SharedNode }[] }>({
      module: 'notes',
      collection: 'notes',
      params: { view: 'shared', ...scopeOf(project) },
      fetch: async (signal) => {
        const result = await moduleRequest<SharedList>('GET', '/api/v1/notes/shared', {
          query: scopeOf(project),
          signal,
        });
        return result.data === undefined
          ? { ...result, data: undefined }
          : { ...result, data: { items: result.data.pages.map((node) => ({ node })) } };
      },
    }),
    select: (snapshot: { items: { node: SharedNode }[] }): SharedList => ({
      pages: snapshot.items.map((entry) => entry.node),
    }),
  };
};

/** `['notes', 'aux', 'shares', ref]`: who the page is shared with, on it and on the pages above. */
export const sharesQuery = (ref: string) =>
  auxQueryOptions<NoteShares>({
    module: 'notes',
    name: 'shares',
    params: ref,
    fetch: (signal) =>
      moduleRequest<NoteShares>('GET', '/api/v1/notes/{key}/shares', {
        pathParams: { key: ref },
        signal,
      }),
  });

/** `POST /api/v1/notes/{key}/shares`. */
export async function addShare(
  ref: string,
  body: AddShare,
  idempotencyKey: string = newIdempotencyKey(),
): Promise<NoteShare> {
  return unwrap(
    await moduleRequest<NoteShare>('POST', '/api/v1/notes/{key}/shares', {
      pathParams: { key: ref },
      body,
      idempotencyKey,
    }),
  );
}

/** `PATCH /api/v1/notes/{key}/shares/{user_id}`. */
export async function setShareRole(
  ref: string,
  userId: string,
  role: ShareRole,
  idempotencyKey: string = newIdempotencyKey(),
): Promise<NoteShare> {
  return unwrap(
    await moduleRequest<NoteShare>('PATCH', '/api/v1/notes/{key}/shares/{user_id}', {
      pathParams: { key: ref, user_id: userId },
      body: { role },
      idempotencyKey,
    }),
  );
}

/** `DELETE /api/v1/notes/{key}/shares/{user_id}`. */
export async function removeShare(
  ref: string,
  userId: string,
  idempotencyKey: string = newIdempotencyKey(),
): Promise<void> {
  unwrap(
    await moduleRequest<undefined>('DELETE', '/api/v1/notes/{key}/shares/{user_id}', {
      pathParams: { key: ref, user_id: userId },
      idempotencyKey,
    }),
  );
}

/** `GET /api/v1/notes?limit=20`: recently updated pages (the server's default order). */
export const recentQuery = () => {
  const project = currentProjectSlug();
  return listQueryOptions<NoteList>({
    module: 'notes',
    collection: 'notes',
    params: { view: 'recent', ...scopeOf(project) },
    // Summaries lack `space`, `breadcrumbs` and `attached`: they merge over a cached full page.
    partialRows: true,
    fetch: (signal) =>
      moduleRequest<NoteList>('GET', '/api/v1/notes', {
        query: { limit: 20, ...scopeOf(project) },
        signal,
      }),
  });
};

export const PAGE_REF = /^N-\d+$/;

/**
 * Recents (plan notes-sidebar-library D1): the pages the person opened, newest first. The shell's
 * visits hold refs and times only (`GET /api/v1/me/visits?prefix=N`); the pages come from the Notes
 * list by ref, which applies the person's access, so a page she can no longer read, or one in the
 * trash, is not in the answer. In collection `notes`, so a renamed or moved page is read again.
 * Each page sits in `{ note }`, as the tree's nodes do: it is no copy of the entity in the ledger.
 */
export const openedQuery = (limit: number) => {
  const project = currentProjectSlug();
  return {
    ...listQueryOptions<OpenedList>({
      module: 'notes',
      collection: 'notes',
      params: { view: 'opened', limit, ...scopeOf(project) },
      fetch: async (signal) => {
        const visits = await moduleRequest<VisitList>('GET', '/api/v1/me/visits', {
          query: { prefix: 'N', limit, ...scopeOf(project) },
          signal,
        });
        if (visits.data === undefined) return { ...visits, data: undefined };
        const opened = visits.data.items.filter((visit) => PAGE_REF.test(visit.ref));
        if (opened.length === 0) return { ...visits, data: { items: [] } };
        const notes = await moduleRequest<NoteList>('GET', '/api/v1/notes', {
          query: {
            q: `ref:${opened.map((visit) => visit.ref).join(',')}`,
            limit,
            ...scopeOf(project),
          },
          signal,
        });
        if (notes.data === undefined) return { ...notes, data: undefined };
        const byKey = new Map(notes.data.items.map((note) => [note.key, note]));
        return {
          ...notes,
          data: {
            items: opened.flatMap((visit) => {
              const note = byKey.get(visit.ref);
              return note === undefined ? [] : [{ note, opened_at: visit.visited_at }];
            }),
          },
        };
      },
    }),
    // Visits have no realtime topic: what another device opened shows when a screen mounts later.
    staleTime: 30_000,
  };
};

/**
 * The pages of `refs` by ref: what this tab opened and `openedQuery` does not hold (the server
 * records a page again only after five minutes). Like there, the list applies the person's access,
 * and each page sits in `{ note }`.
 */
export const pagesByRefQuery = (refs: readonly string[]) => {
  const project = currentProjectSlug();
  return listQueryOptions<{ items: Pick<OpenedPage, 'note'>[] }>({
    module: 'notes',
    collection: 'notes',
    params: { view: 'opened', refs: refs.join(','), ...scopeOf(project) },
    fetch: async (signal) => {
      const notes = await moduleRequest<NoteList>('GET', '/api/v1/notes', {
        query: { q: `ref:${refs.join(',')}`, limit: refs.length, ...scopeOf(project) },
        signal,
      });
      if (notes.data === undefined) return { ...notes, data: undefined };
      return { ...notes, data: { items: notes.data.items.map((note) => ({ note })) } };
    },
  });
};

/** `GET /api/v1/notes/trash`: trashed pages (30 days). */
export const trashQuery = () =>
  listQueryOptions<TrashList>({
    module: 'notes',
    collection: 'notes',
    params: { view: 'trash' },
    fetch: (signal) => moduleRequest<TrashList>('GET', '/api/v1/notes/trash', { signal }),
  });

/** `['notes', 'aux', 'edits', ref]`: the page's recorded agent edits. */
export const editsQuery = (ref: string) =>
  auxQueryOptions<AgentEditList>({
    module: 'notes',
    name: 'edits',
    params: ref,
    fetch: (signal) =>
      moduleRequest<AgentEditList>('GET', '/api/v1/notes/{key}/edits', {
        pathParams: { key: ref },
        signal,
      }),
  });

/** `POST /api/v1/notes`; one `Idempotency-Key` per user action. */
export async function createNote(
  body: CreateNote,
  idempotencyKey: string = newIdempotencyKey(),
): Promise<Note> {
  return unwrap(
    await moduleRequest<Note>('POST', '/api/v1/notes', {
      body,
      query: scopeOf(currentProjectSlug()),
      idempotencyKey,
    }),
  );
}

/** `PATCH /api/v1/notes/{key}` for `useOptimisticPatch` (merge-patch, no `If-Match`). */
export const patchNote = (ref: string, body: NotePatch, idempotencyKey: string) =>
  moduleRequest<Note>('PATCH', '/api/v1/notes/{key}', {
    pathParams: { key: ref },
    body,
    idempotencyKey,
  });

/** `DELETE /api/v1/notes/{key}`: the page and its subtree go to the trash. */
export async function trashNote(
  ref: string,
  idempotencyKey: string = newIdempotencyKey(),
): Promise<void> {
  unwrap(
    await moduleRequest<undefined>('DELETE', '/api/v1/notes/{key}', {
      pathParams: { key: ref },
      idempotencyKey,
    }),
  );
}

/** `POST /api/v1/notes/{key}:restore`. */
export async function restoreNote(
  ref: string,
  idempotencyKey: string = newIdempotencyKey(),
): Promise<Note> {
  return unwrap(
    await moduleRequest<Note>('POST', '/api/v1/notes/{key}:restore', {
      pathParams: { key: ref },
      idempotencyKey,
    }),
  );
}

/**
 * `POST /api/v1/notes/{key}:move`. A move that changes who can see the page answers `409` until
 * the body carries `confirm_visibility_change: true`; the caller shows the confirmation.
 */
export async function moveNote(
  ref: string,
  body: MoveNote,
  idempotencyKey: string = newIdempotencyKey(),
): Promise<Note> {
  return unwrap(
    await moduleRequest<Note>('POST', '/api/v1/notes/{key}:move', {
      pathParams: { key: ref },
      body,
      idempotencyKey,
    }),
  );
}

/** `POST /api/v1/notes/{key}:attach {target}`. */
export async function attachNote(
  ref: string,
  target: string,
  idempotencyKey: string = newIdempotencyKey(),
): Promise<Note> {
  return unwrap(
    await moduleRequest<Note>('POST', '/api/v1/notes/{key}:attach', {
      pathParams: { key: ref },
      body: { target },
      idempotencyKey,
    }),
  );
}

/** `POST /api/v1/notes/{key}:detach {target}`. */
export async function detachNote(
  ref: string,
  target: string,
  idempotencyKey: string = newIdempotencyKey(),
): Promise<Note> {
  return unwrap(
    await moduleRequest<Note>('POST', '/api/v1/notes/{key}:detach', {
      pathParams: { key: ref },
      body: { target },
      idempotencyKey,
    }),
  );
}

/** `POST /api/v1/notes/spaces`. */
export async function createSpace(
  body: CreateSpaceBody,
  idempotencyKey: string = newIdempotencyKey(),
): Promise<Space> {
  return unwrap(
    await moduleRequest<Space>('POST', '/api/v1/notes/spaces', {
      body,
      query: scopeOf(currentProjectSlug()),
      idempotencyKey,
    }),
  );
}

/** `POST /api/v1/notes/{key}/edits/{edit_id}:revert`. Conflicts come back in the result, not as an error. */
export async function revertEdit(
  ref: string,
  editId: string,
  idempotencyKey: string = newIdempotencyKey(),
): Promise<EditRevertResult> {
  return unwrap(
    await moduleRequest<EditRevertResult>('POST', '/api/v1/notes/{key}/edits/{edit_id}:revert', {
      pathParams: { key: ref, edit_id: editId },
      idempotencyKey,
    }),
  );
}

export interface ContentParams {
  block_ids?: boolean;
  section?: string;
  min_version?: number;
  cursor?: string;
}

/** `GET /api/v1/notes/{key}/content?format=markdown`: the page body as Markdown (`body` is a string). */
export async function fetchContent(
  ref: string,
  params: ContentParams = {},
  signal?: AbortSignal,
): Promise<NoteContent> {
  const query: Record<string, string | number | undefined> = { format: 'markdown' };
  if (params.block_ids !== undefined) query['block_ids'] = String(params.block_ids);
  if (params.section !== undefined) query['section'] = params.section;
  if (params.min_version !== undefined) query['min_version'] = params.min_version;
  if (params.cursor !== undefined) query['cursor'] = params.cursor;
  return unwrap(
    await moduleRequest<NoteContent>('GET', '/api/v1/notes/{key}/content', {
      pathParams: { key: ref },
      query,
      signal,
    }),
  );
}
