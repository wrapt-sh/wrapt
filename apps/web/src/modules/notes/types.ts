import type { Paths } from '@wrapt/api-client/client';

/*
 * The Notes DTOs are the generated OpenAPI types (WK2a), read off `Paths` the way the
 * other modules do it. Nothing here is hand-mirrored from the Rust code any more.
 */

type Json<T> = T extends { content: { 'application/json': infer B } } ? B : never;
type Ok<Op> = Op extends { responses: { 200: infer R } } ? Json<R> : never;
/**
 * The server always writes an `Option` field (as `null`), but OpenAPI marks it optional; this
 * makes such fields required again so the screens read `null`, not `undefined`.
 */
type Wire<T> = { [K in keyof T]-?: Exclude<T[K], undefined> };
type Body<Op> = Op extends { requestBody: { content: { 'application/json': infer B } } }
  ? B
  : never;

/** The accountable user and how they acted (the shell's `Attribution`, from the generated document). */
export type Attribution = Note['created_by'];

/** `Space` (`GET /notes/spaces` items). `ref` is `notes_space:<uuid>`. */
type RawSpaceList = Ok<Paths['/api/v1/notes/spaces']['get']>;
export type Space = Wire<RawSpaceList['items'][number]>;
export interface SpaceList {
  items: Space[];
}
export type SpaceKind = Space['kind'];
export type SpaceRole = Space['default_role'];
export type AgentPolicy = Space['default_agent_policy'];

/** `POST /notes/spaces`. */
export type CreateSpaceBody = Body<Paths['/api/v1/notes/spaces']['post']>;
export type SpaceMember =
  Ok<Paths['/api/v1/notes/spaces/{id}/members']['get']> extends {
    items: (infer M)[];
  }
    ? M
    : never;

/** `GET /notes/{key}` (also `POST /notes`, `PATCH`, `:move`, `:restore`). */
export type Note = Wire<Ok<Paths['/api/v1/notes/{key}']['get']>>;
export type NoteSpace = Note['space'];
export type Breadcrumb = Note['breadcrumbs'][number];
export type AttachedRef = Note['attached'][number];

/** `GET /notes/{key}/shares`: the people a page is shared with (NTS-FR-91). */
type RawShares = Ok<Paths['/api/v1/notes/{key}/shares']['get']>;
export type NoteShare = Wire<RawShares['items'][number]>;
export interface NoteShares extends Wire<Omit<RawShares, 'items'>> {
  items: NoteShare[];
}
export type ShareRole = NoteShare['role'];
/** `POST /notes/{key}/shares`. */
export type AddShare = Body<Paths['/api/v1/notes/{key}/shares']['post']>;

/** `GET /notes/shared`: the Shared section, sub-pages included. */
type RawShared = Ok<Paths['/api/v1/notes/shared']['get']>;
export type SharedNode = Wire<RawShared['pages'][number]>;
export interface SharedList {
  pages: SharedNode[];
}

/** `GET /notes`: a row of the recently-updated list (no breadcrumbs, no space name). */
type NotePage = Extract<Ok<Paths['/api/v1/notes']['get']>, { next_cursor: unknown }>;
export type NoteSummary = Wire<NotePage['items'][number]>;

/** `GET /notes`. */
export interface NoteList {
  items: NoteSummary[];
  next_cursor?: string | null;
}

/** `GET /me/visits`: the refs the person opened, newest first (the shell records them). */
export type VisitList = Ok<Paths['/api/v1/me/visits']['get']>;

/** A row of Recents: a page the person opened and can read now. */
export interface OpenedPage {
  note: NoteSummary;
  opened_at: string;
}
export interface OpenedList {
  items: OpenedPage[];
}

/** `GET /notes/trash`: the roots of trashed batches (`pages` counts the batch). */
type RawTrashList = Ok<Paths['/api/v1/notes/trash']['get']>;
export interface TrashList {
  items: TrashItem[];
}
export type TrashItem = Wire<RawTrashList['items'][number]>;

/** `GET /notes/spaces/{id}/tree`. */
type RawTreeList = Ok<Paths['/api/v1/notes/spaces/{id}/tree']['get']>;
export type TreeNode = Wire<RawTreeList['items'][number]>;
export interface TreeList {
  items: TreeNode[];
}
/** What a row shows of a page, from a space's tree or from Shared. */
export type PageNode = Pick<TreeNode, 'key' | 'title' | 'icon' | 'parent' | 'rank' | 'role'>;

/** `POST /notes`. */
export type CreateNote = Body<Paths['/api/v1/notes']['post']>;

/** `PATCH /notes/{key}`: merge-patch; `null` clears the icon or the page's agent policy. */
export type NotePatch = Body<Paths['/api/v1/notes/{key}']['patch']>;

/** `POST /notes/{key}:move`. */
export type MoveNote = Body<Paths['/api/v1/notes/{key}:move']['post']>;

/** `GET /notes/{key}/content`; `body` is a string for Markdown. */
export type NoteContent = Wire<Ok<Paths['/api/v1/notes/{key}/content']['get']>>;
export type ContentFormat = NoteContent['format'];
export type OutlineEntry = NoteContent['outline'][number];

/** `GET /notes/{key}/edits`. */
type RawAgentEditList = Ok<Paths['/api/v1/notes/{key}/edits']['get']>;
export interface AgentEditList {
  items: AgentEditRecord[];
}
export type AgentEditRecord = Wire<RawAgentEditList['items'][number]>;
export type EditSummary = AgentEditRecord['summary'];

/** `POST /notes/{key}/edits/{edit_id}:revert`; conflicts come back in a `200`. */
export type EditRevertResult = Ok<Paths['/api/v1/notes/{key}/edits/{edit_id}:revert']['post']>;
export type RevertConflict = EditRevertResult['conflicts'][number];
