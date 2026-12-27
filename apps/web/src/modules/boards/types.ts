/*
 * The Boards REST shapes are the generated OpenAPI schemas (`@wrapt/api-client/platform`,
 * `platform/boards.ts`); nothing is mirrored by hand. Timestamps are RFC 3339 strings, ids are UUID
 * strings. The server writes an optional Rust field as `null`, but OpenAPI marks it optional, so
 * the screens read `field ?? null`.
 */
import type {
  AddBoardMemberBody,
  BoardPage as GeneratedBoardPage,
  BoardPatchBody,
  BoardRecord as GeneratedBoardRecord,
  CreateBoardBody,
  DuplicateBoardBody,
} from '@wrapt/api-client/platform';

export type {
  AgentPolicy,
  BoardFolder,
  BoardFolderList,
  BoardMember,
  BoardMemberList,
  BoardRole,
  BoardTemplate,
  BoardTemplateList,
  BoardVisibility,
  PreviewShape,
  CreateBoardFolderBody,
  SaveAsTemplateBody,
  TemplateKind,
  TemplatePreview,
} from '@wrapt/api-client/platform';

/** The body of `POST /boards/{key}:saveFrameAsTemplate` (the generated schema's `SaveFrameAsTemplateBody`). */
export interface SaveFrameTemplateBody {
  frame_id: string;
  title?: string;
  category?: string;
  description?: string;
}

export type AddBoardMember = AddBoardMemberBody;
/** `folder_id` takes a board into a folder, or out of it with `null` (BD7b). */
export type BoardPatch = BoardPatchBody & { folder_id?: string | null };
export type CreateBoard = CreateBoardBody;
export type DuplicateBoard = DuplicateBoardBody;

/** Where a board came from: `{ kind: 'template' | 'copy' | 'miro' | 'agent', ref, ... }`. */
export interface BoardSource {
  kind: string;
  ref?: string;
  [field: string]: unknown;
}

/**
 * A board as the API returns it. The OpenAPI document types `source` as an empty object, so the
 * one field is narrowed to what the server writes (the wire is the same).
 */
export type BoardRecord = Omit<GeneratedBoardRecord, 'source'> & {
  source?: BoardSource | null;
  /** The folder the board is filed in; `null` or absent when it is in none (BD7b). */
  folder_id?: string | null;
};

/** `GET /api/v1/boards`: a keyset page. */
export interface BoardPage extends Omit<GeneratedBoardPage, 'items'> {
  items: BoardRecord[];
}

/** `GET /api/v1/boards?filter=`. */
export type BoardFilter = 'all' | 'mine' | 'starred' | 'templates' | 'archived' | 'trash';
/** `GET /api/v1/boards?sort=`. */
export type BoardSort = 'opened' | 'edited' | 'created' | 'title';

/** The list screen's query: what `GET /api/v1/boards` is asked. */
export interface BoardListQuery {
  filter: BoardFilter;
  sort: BoardSort;
  q: string;
  /** `GET /api/v1/boards?folder=`: a folder id, or `none` for the boards in no folder. Omitted: all. */
  folder?: string | undefined;
}

/**
 * `POST /api/v1/boards/{key}/link-preview`: what the server read from a link. `unavailable` comes
 * with the url only (the card then shows the host name). Until the generated client has the
 * endpoint (`openapi:gen`), the request in `requests.ts` and this shape are hand-written.
 */
export interface LinkPreviewResult {
  url: string;
  title?: string;
  description?: string;
  site?: string;
  status: 'loaded' | 'unavailable';
}
