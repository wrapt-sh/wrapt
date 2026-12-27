import type { ResolvedRefDto } from '@wrapt/api-client/platform';
import { parseMarkdown } from '@wrapt/editor/markdown';
import { delay, http, HttpResponse, type HttpHandler } from 'msw';
import { findMockUser, MOCK_USERS } from './fixtures';
import {
  FIXTURE_AGENT_EDIT,
  FIXTURE_NOTES,
  MIRROR_NOTES,
  FIXTURE_PROPOSAL_EDIT,
  FIXTURE_SPACES,
  SHARED_NOTES,
  SHARED_SPACE,
  type FixtureNote,
  type FixtureSpace,
  type ShareRole,
  type SpaceKind,
  type SpaceRole,
} from './notes-fixtures';
import {
  authenticate,
  authenticateUnsafe,
  decodeCursor,
  encodeCursor,
  etag,
  idempotencyStore,
  listParams,
  problem,
  type Authed,
} from './http';
import { mockLinkItem, mockLinks } from './links';
import { commitChange } from './realtime';
import { mockTasks } from './tasks';

/**
 * `/api/v1/notes*` for `pnpm dev:mock` and the tests (WK2b D2, D15): the provisional contract of
 * WK2a D16 with its rules where the screens depend on them. Spaces with `my_role` per user (the
 * signed-in user's private space last), the tree, create, merge-patch, move (a cycle is `422`, a
 * visibility change `409` until `confirm_visibility_change`), trash with its 30 days and restore,
 * attach and detach, content (Markdown or ProseMirror), export, agent edits and revert, and
 * `:edit` with the five operations. Writes honour `Idempotency-Key` and send the realtime
 * `change` frames of the server's feed (`entity:N-n` and `collection:notes`). Fictional data.
 *
 * Test toggles live on `mockNotes`; `resetMockNotes()` restores the data and clears them.
 */

const ROLE_RANK: Record<SpaceRole, number> = { viewer: 0, commenter: 1, editor: 2, admin: 3 };
export const TRASH_DAYS = 30;
const DAY_MS = 86_400_000;
/** The fixture "now": pages are updated before it, so the order does not depend on the clock. */
const BASE_TIME = Date.UTC(2026, 9, 24, 12, 0, 0);

export interface SpaceRecord {
  id: string;
  name: string;
  icon: string | null;
  kind: SpaceKind;
  owner_id: string | null;
  rank: string;
  default_role: SpaceRole;
  default_agent_policy: 'direct' | 'review' | 'read_only';
  members: Map<string, SpaceRole>;
  version: number;
  created_at: string;
  updated_at: string;
  archived_at: string | null;
}

export interface NoteRecord {
  id: string;
  number: number;
  key: string;
  spaceId: string;
  /** The parent page's key; `null` at the top of a space. */
  parent: string | null;
  rank: string;
  title: string;
  icon: string | null;
  ownerId: string;
  agentPolicy: 'direct' | 'review' | 'read_only' | null;
  version: number;
  docVersion: number;
  createdAt: string;
  updatedAt: string;
  createdByAgent: boolean;
  /** Attached refs, in order. */
  attached: string[];
  markdown: string;
  deletedAt: string | null;
  /** Who trashed the page (the batch root's `deleted_by`). */
  deletedBy: string | null;
  trashBatch: string | null;
}

/** One person a page is shared with (NTS-FR-91). */
export interface ShareRecord {
  userId: string;
  role: ShareRole;
  at: string;
  by: string;
}

export interface AgentEditRecord {
  id: string;
  noteKey: string;
  source_ref: string;
  created_at: string;
  summary: { changed: number; inserted: number; deleted: number };
  revertable: boolean;
  reverted_at: string | null;
  /** The `PC-n` an edit applied through the review gate came from. */
  proposal?: string | null;
  /** The user the agent acted for (the server's `on_behalf_of`; it has no provider field). */
  on_behalf_of?: string | null;
}

export interface NotesRequestLog {
  method: string;
  path: string;
  idempotencyKey: string | null;
  ifMatch: string | null;
  body: unknown;
}

export type NoteEventType =
  'created' | 'child_block' | 'edited' | 'moved' | 'shared' | 'trashed' | 'restored' | 'purged';
export type NoteListener = (event: { type: NoteEventType; note: NoteRecord }) => void;

export interface MockNotes {
  spaces: Map<string, SpaceRecord>;
  notes: Map<string, NoteRecord>;
  /** The shares of each page, by its key. */
  shares: Map<string, ShareRecord[]>;
  edits: AgentEditRecord[];
  nextNumber: number;
  /** Fail the next `times` writes with `status` (a problem+json body, with `detail` when given). */
  failWrites: { status: number; times: number; detail?: string } | undefined;
  /** Hold every response for this long (ms). */
  delayMs: number;
  /** Answer the next revert with a conflict instead of reverting. */
  revertConflict: boolean;
  /** How long the sub-page block job waits after a create (ms); tests raise it to act first. */
  childBlockDelayMs: number;
  /** Writes received, in order. */
  writes: NotesRequestLog[];
  /** The current Markdown of a note, when something else (the collaboration mock) holds it. */
  liveMarkdown: ((id: string) => string | undefined) | undefined;
  listeners: Set<NoteListener>;
}

const MAYA = MOCK_USERS[0]?.user.id ?? '';
const TOM = MOCK_USERS[1]?.user.id ?? '';
const INES = MOCK_USERS[3]?.user.id ?? '';
const OMAR = MOCK_USERS[4]?.user.id ?? '';
const PEOPLE = { maya: MAYA, tom: TOM, ines: INES, omar: OMAR } as const;

const uuid = (block: string, n: number): string =>
  `0198f0c0-${block}-7000-8000-${String(n).padStart(12, '0')}`;
const spaceUuid = (index: number): string => uuid('1000', index + 1);
/** Every user has a private space of their own, with an id derived from theirs. */
export const privateSpaceId = (userId: string): string =>
  `0198f0c0-1100-7000-8000-${userId.slice(-12)}`;

const ALPHABET = '0123456789abcdefghijklmnopqrstuvwxyz';

/** A rank strictly between `low` and `high` (either may be absent), over base 36 digits. */
export function rankBetween(low?: string, high?: string): string {
  let upper = high ?? '';
  let prefix = '';
  for (let i = 0; ; i++) {
    const a = i < (low?.length ?? 0) ? ALPHABET.indexOf((low ?? '')[i] ?? '0') : 0;
    const b = upper !== '' && i < upper.length ? ALPHABET.indexOf(upper[i] ?? 'z') : 36;
    if (b - a > 1) return prefix + (ALPHABET[Math.floor((a + b) / 2)] ?? 'i');
    prefix += ALPHABET[a] ?? '0';
    // The digit below the upper one: the rest of the rank is no longer bounded from above.
    if (b === a + 1) upper = '';
  }
}

function buildSpace(fixture: FixtureSpace, index: number): SpaceRecord {
  return {
    id: spaceUuid(index),
    name: fixture.name,
    icon: fixture.icon,
    kind: fixture.kind,
    owner_id: null,
    rank: rankBetween(index === 0 ? undefined : String.fromCharCode(96 + index)),
    default_role: fixture.defaultRole,
    default_agent_policy: 'direct',
    members: new Map(
      Object.entries(fixture.members).map(([person, role]) => [
        PEOPLE[person as keyof typeof PEOPLE],
        role,
      ]),
    ),
    version: 1,
    created_at: new Date(BASE_TIME - 30 * DAY_MS).toISOString(),
    updated_at: new Date(BASE_TIME - 30 * DAY_MS).toISOString(),
    archived_at: null,
  };
}

function privateSpace(userId: string): SpaceRecord {
  const fixture = FIXTURE_SPACES.find((s) => s.slug === 'private') as FixtureSpace;
  return {
    ...buildSpace(fixture, 99),
    id: privateSpaceId(userId),
    owner_id: userId,
    rank: 'zz',
  };
}

function initial(): Pick<MockNotes, 'spaces' | 'notes' | 'shares' | 'edits' | 'nextNumber'> {
  const spaces = new Map<string, SpaceRecord>();
  const slugToId = new Map<string, string>();
  FIXTURE_SPACES.forEach((fixture, index) => {
    if (fixture.slug === 'private') return;
    const space = buildSpace(fixture, index);
    spaces.set(space.id, space);
    slugToId.set(fixture.slug, space.id);
  });
  // Maya's private space exists from the start; other users get theirs on first listing.
  const mine = privateSpace(MAYA);
  spaces.set(mine.id, mine);
  slugToId.set('private', mine.id);

  const notes = new Map<string, NoteRecord>();
  const lastRank = new Map<string, string>();
  const numberToKey = (n: number) => `N-${String(n)}`;
  for (const f of FIXTURE_NOTES) {
    const key = numberToKey(f.number);
    const spaceId = slugToId.get(f.space) as string;
    const parent = f.parent === undefined ? null : numberToKey(f.parent);
    const group = `${spaceId}/${parent ?? ''}`;
    const rank = rankBetween(lastRank.get(group));
    lastRank.set(group, rank);
    const updated = new Date(BASE_TIME - f.updatedMinutesAgo * 60_000).toISOString();
    notes.set(key, {
      id: uuid('2000', f.number),
      number: f.number,
      key,
      spaceId,
      parent,
      rank,
      title: f.title,
      icon: f.icon ?? null,
      ownerId: PEOPLE[f.owner],
      agentPolicy: null,
      version: 1,
      docVersion: 1,
      createdAt: new Date(BASE_TIME - 20 * DAY_MS).toISOString(),
      updatedAt: updated,
      createdByAgent: false,
      attached: [...(f.attached ?? [])],
      markdown: f.markdown,
      deletedAt: null,
      deletedBy: null,
      trashBatch: null,
    });
  }
  const edits: AgentEditRecord[] = [
    {
      id: FIXTURE_AGENT_EDIT.id,
      noteKey: numberToKey(FIXTURE_AGENT_EDIT.noteNumber),
      source_ref: FIXTURE_AGENT_EDIT.sourceRef,
      created_at: new Date(BASE_TIME - FIXTURE_AGENT_EDIT.minutesAgo * 60_000).toISOString(),
      summary: { ...FIXTURE_AGENT_EDIT.summary },
      revertable: true,
      reverted_at: null,
      proposal: null,
      on_behalf_of: MAYA,
    },
    {
      id: FIXTURE_PROPOSAL_EDIT.id,
      noteKey: numberToKey(FIXTURE_PROPOSAL_EDIT.noteNumber),
      source_ref: FIXTURE_PROPOSAL_EDIT.sourceRef,
      created_at: new Date(BASE_TIME - FIXTURE_PROPOSAL_EDIT.minutesAgo * 60_000).toISOString(),
      summary: { ...FIXTURE_PROPOSAL_EDIT.summary },
      revertable: false,
      reverted_at: null,
      proposal: FIXTURE_PROPOSAL_EDIT.proposal,
      on_behalf_of: MAYA,
    },
  ];
  return { spaces, notes, shares: new Map(), edits, nextNumber: FIXTURE_NOTES.length + 1 };
}

export const mockNotes: MockNotes = {
  ...initial(),
  failWrites: undefined,
  delayMs: 0,
  revertConflict: false,
  childBlockDelayMs: 0,
  writes: [],
  liveMarkdown: undefined,
  listeners: new Set(),
};

const store = idempotencyStore();

/** Adds the pages of `fixtures` after those their spaces hold. */
function seedNotes(
  fixtures: readonly FixtureNote[],
  spaceFor: (fixture: FixtureNote) => SpaceRecord | undefined,
): void {
  for (const f of fixtures) {
    const space = spaceFor(f);
    if (space === undefined) continue;
    const parent = f.parent === undefined ? null : `N-${String(f.parent)}`;
    const ranks = [...mockNotes.notes.values()]
      .filter((n) => n.spaceId === space.id && n.parent === parent)
      .map((n) => n.rank)
      .sort();
    const key = `N-${String(f.number)}`;
    mockNotes.notes.set(key, {
      id: uuid('2000', f.number),
      number: f.number,
      key,
      spaceId: space.id,
      parent,
      rank: rankBetween(ranks.at(-1)),
      title: f.title,
      icon: f.icon ?? null,
      ownerId: PEOPLE[f.owner],
      agentPolicy: null,
      version: 1,
      docVersion: 1,
      createdAt: new Date(BASE_TIME - 20 * DAY_MS).toISOString(),
      updatedAt: new Date(BASE_TIME - f.updatedMinutesAgo * 60_000).toISOString(),
      createdByAgent: false,
      attached: [...(f.attached ?? [])],
      markdown: f.markdown,
      deletedAt: null,
      deletedBy: null,
      trashBatch: null,
    });
    mockNotes.nextNumber = Math.max(mockNotes.nextNumber, f.number + 1);
    if (f.sharedWith === undefined) continue;
    mockNotes.shares.set(
      key,
      f.sharedWith.map((share) => ({
        userId: PEOPLE[share.person],
        role: share.role,
        at: new Date(BASE_TIME - share.daysAgo * DAY_MS).toISOString(),
        by: PEOPLE[f.owner],
      })),
    );
  }
}

/** Adds N-14 (the mockup's default page) and N-15 (an empty page) to the mock data (UI5 D13). */
export function seedMirrorNotes(): void {
  seedNotes(MIRROR_NOTES, (f) =>
    [...mockNotes.spaces.values()].find((s) => s.name.toLowerCase() === f.space),
  );
}

/**
 * Adds shared pages (NTS-FR-91): one of Maya's private pages that she shared, and what others
 * shared with her, from Tom's private space and from a teamspace she is not in.
 */
export function seedSharedNotes(): void {
  ensurePrivateSpace(TOM);
  const partners = buildSpace(SHARED_SPACE, FIXTURE_SPACES.length);
  mockNotes.spaces.set(partners.id, partners);
  seedNotes(SHARED_NOTES, (f) =>
    f.space === SHARED_SPACE.slug
      ? partners
      : mockNotes.spaces.get(privateSpaceId(PEOPLE[f.owner])),
  );
}

export function resetMockNotes(): void {
  generation += 1;
  Object.assign(mockNotes, initial());
  mockNotes.failWrites = undefined;
  mockNotes.delayMs = 0;
  mockNotes.revertConflict = false;
  mockNotes.childBlockDelayMs = 0;
  mockNotes.writes = [];
  store.clear();
}

/**
 * A new project, for the Notes captures (`localStorage['wrapt.mock.notesEmpty'] = '1'`): each
 * person's private space, with nothing in it.
 */
export function emptyMockNotes(): void {
  mockNotes.notes.clear();
  mockNotes.shares.clear();
  for (const space of [...mockNotes.spaces.values()]) {
    if (space.kind !== 'private') mockNotes.spaces.delete(space.id);
  }
}

/** `markdown` with a sub-page block for `key` at the end. */
export function withChildPage(markdown: string, key: string): string {
  const block = `\`\`\`harness-subpage\n${key}\n\`\`\`\n`;
  const body = markdown.trimEnd();
  return body === '' ? block : `${body}\n\n${block}`;
}

/** Bumped by `resetMockNotes`, so a job scheduled before a reset does nothing. */
let generation = 0;

/**
 * The backend's `notes.child_block` job (`run_append_child`): it runs after the create, and skips
 * when the child is gone or the parent already holds a sub-page block for it (the slash menu's
 * "Sub-page" inserts its own block locally first). The live document is checked through
 * `liveMarkdown`; the `child_block` event lets `collab.ts` append to it without reseeding.
 */
function scheduleChildBlock(childKey: string): void {
  const scheduled = generation;
  setTimeout(() => {
    if (scheduled !== generation) return;
    const child = mockNotes.notes.get(childKey);
    const parent = child?.parent ? mockNotes.notes.get(child.parent) : undefined;
    if (!child || child.deletedAt !== null || !parent) return;
    const marker = `harness-subpage\n${childKey}\n`;
    if ((mockNotes.liveMarkdown?.(parent.id) ?? parent.markdown).includes(marker)) return;
    if (!parent.markdown.includes(marker))
      parent.markdown = withChildPage(parent.markdown, childKey);
    emit('child_block', child);
  }, mockNotes.childBlockDelayMs);
}

function emit(type: NoteEventType, note: NoteRecord): void {
  for (const listener of mockNotes.listeners) listener({ type, note });
}

// ---------------------------------------------------------------------------------------------
// Access
// ---------------------------------------------------------------------------------------------

/** The user's role in a space, or `null` when the space is invisible to them. */
export function roleIn(space: SpaceRecord, userId: string): SpaceRole | null {
  if (space.kind === 'private') return space.owner_id === userId ? 'admin' : null;
  const member = space.members.get(userId) ?? null;
  if (space.kind === 'restricted') return member;
  const base: SpaceRole = findMockUser(userId)?.role === 'guest' ? 'viewer' : space.default_role;
  return member !== null && ROLE_RANK[member] > ROLE_RANK[base] ? member : base;
}

const canWrite = (role: SpaceRole | null): boolean => role !== null && ROLE_RANK[role] >= 2;

function ensurePrivateSpace(userId: string): void {
  if (!mockNotes.spaces.has(privateSpaceId(userId))) {
    const space = privateSpace(userId);
    mockNotes.spaces.set(space.id, space);
  }
}

const KIND_ORDER: Record<SpaceKind, number> = { workspace: 0, restricted: 1, private: 2 };

/** The spaces the user sees: workspace, then restricted, then their private space last. */
function visibleSpaces(userId: string): SpaceRecord[] {
  ensurePrivateSpace(userId);
  return [...mockNotes.spaces.values()]
    .filter((s) => s.archived_at === null && roleIn(s, userId) !== null)
    .sort((a, b) => KIND_ORDER[a.kind] - KIND_ORDER[b.kind] || (a.rank < b.rank ? -1 : 1));
}

const spaceOf = (note: NoteRecord): SpaceRecord =>
  mockNotes.spaces.get(note.spaceId) as SpaceRecord;

/** Every share that reaches the page: its own, then those of the pages above, nearest first. */
function sharesReaching(note: NoteRecord): { share: ShareRecord; from: NoteRecord }[] {
  return [note, ...ancestors(note).reverse()].flatMap((from) =>
    (mockNotes.shares.get(from.key) ?? []).map((share) => ({ share, from })),
  );
}

/** The user's role on a page: the higher of the space's and a share's. The trash drops shares. */
export function roleOfNote(note: NoteRecord, userId: string): SpaceRole | null {
  const space = mockNotes.spaces.get(note.spaceId);
  let best = space ? roleIn(space, userId) : null;
  if (note.deletedAt !== null) return best;
  for (const { share } of sharesReaching(note)) {
    if (share.userId === userId && (best === null || ROLE_RANK[share.role] > ROLE_RANK[best]))
      best = share.role;
  }
  return best;
}

const shareCount = (note: NoteRecord): number =>
  new Set(sharesReaching(note).map(({ share }) => share.userId)).size;

// ---------------------------------------------------------------------------------------------
// DTOs
// ---------------------------------------------------------------------------------------------

const attribution = (userId: string) => ({
  user_id: userId,
  via: { type: 'user', user_id: userId },
});

function toSpace(space: SpaceRecord, userId: string) {
  return {
    id: space.id,
    ref: `notes_space:${space.id}`,
    version: space.version,
    name: space.name,
    icon: space.icon,
    kind: space.kind,
    owner_id: space.owner_id,
    rank: space.rank,
    default_role: space.default_role,
    default_agent_policy: space.default_agent_policy,
    project: null,
    my_role: roleIn(space, userId),
    member_count: space.kind === 'restricted' ? space.members.size : null,
    created_at: space.created_at,
    updated_at: space.updated_at,
    archived_at: space.archived_at,
  };
}

function ancestors(note: NoteRecord): NoteRecord[] {
  const chain: NoteRecord[] = [];
  let at = note.parent === null ? undefined : mockNotes.notes.get(note.parent);
  while (at !== undefined && chain.length < 50) {
    chain.unshift(at);
    at = at.parent === null ? undefined : mockNotes.notes.get(at.parent);
  }
  return chain;
}

/** Titles of tasks the Tasks mock does not serve to Notes (the mirror page N-14 attaches them). */
const ATTACHED_TITLES: Readonly<Record<string, string>> = {
  'T-209': 'Move thread VMs to base image wrapt-2026.10.18',
  'T-212': 'Rotate shared account automatically on rate limit',
};

function attachedTitle(ref: string): string | null {
  const known = ATTACHED_TITLES[ref];
  if (known !== undefined) return known;
  const task = mockTasks.items.get(ref);
  if (task) return task.title;
  return mockNotes.notes.get(ref)?.title ?? null;
}

export function toNote(note: NoteRecord, userId: string) {
  const space = spaceOf(note);
  const spaceRole = roleIn(space, userId);
  // Only what the reader can open is named: the pages above, and the space to those it gives a role.
  const above = ancestors(note).filter((a) => roleOfNote(a, userId) !== null);
  return {
    id: note.id,
    key: note.key,
    ref: note.key,
    version: note.version,
    created_at: note.createdAt,
    updated_at: note.updatedAt,
    created_by: attribution(note.ownerId),
    updated_by: attribution(note.ownerId),
    archived_at: null,
    deleted_at: note.deletedAt,
    url: `/notes/${note.key}`,
    number: note.number,
    space: { id: space.id, name: spaceRole === null ? null : space.name, kind: space.kind },
    parent: above.some((a) => a.key === note.parent) ? note.parent : null,
    breadcrumbs: above.map((a) => ({ key: a.key, title: a.title })),
    title: note.title,
    icon: note.icon,
    owner_id: note.ownerId,
    agent_policy: note.agentPolicy,
    effective_agent_policy: note.agentPolicy ?? space.default_agent_policy,
    doc_version: note.docVersion,
    attached: note.attached.map((ref) => ({ ref, title: attachedTitle(ref) })),
    created_by_agent: note.createdByAgent,
    role: roleOfNote(note, userId) ?? 'viewer',
    space_role: spaceRole,
    share_count: shareCount(note),
  };
}

/** A row of `GET /notes` and `:query` (the server's `NoteSummary`: no space name, no breadcrumbs). */
export function toNoteSummary(note: NoteRecord, userId: string) {
  const parent = note.parent === null ? undefined : mockNotes.notes.get(note.parent);
  return {
    id: note.id,
    key: note.key,
    ref: note.key,
    version: note.version,
    created_at: note.createdAt,
    updated_at: note.updatedAt,
    created_by_agent: note.createdByAgent,
    icon: note.icon,
    owner_id: note.ownerId,
    parent: parent && roleOfNote(parent, userId) !== null ? parent.key : null,
    space_id: note.spaceId,
    title: note.title,
  };
}

/** A row of `GET /notes/trash` (the server's `TrashedNote`: the root of a batch). */
function toTrashed(note: NoteRecord) {
  const pages = [...mockNotes.notes.values()].filter(
    (n) => n.trashBatch !== null && n.trashBatch === note.trashBatch,
  ).length;
  return {
    id: note.id,
    key: note.key,
    title: note.title,
    icon: note.icon,
    space_id: note.spaceId,
    deleted_at: note.deletedAt ?? '',
    deleted_by: note.deletedBy ?? note.ownerId,
    pages,
  };
}

// ---------------------------------------------------------------------------------------------
// Tree helpers
// ---------------------------------------------------------------------------------------------

const live = (note: NoteRecord): boolean => note.deletedAt === null;
const byRank = (a: NoteRecord, b: NoteRecord): number =>
  a.rank < b.rank ? -1 : a.rank > b.rank ? 1 : a.number - b.number;

function siblings(spaceId: string, parent: string | null): NoteRecord[] {
  return [...mockNotes.notes.values()]
    .filter((n) => live(n) && n.spaceId === spaceId && n.parent === parent)
    .sort(byRank);
}

function liveChildren(key: string): NoteRecord[] {
  return [...mockNotes.notes.values()].filter((n) => live(n) && n.parent === key).sort(byRank);
}

/** The page and its live descendants, depth first in rank order. */
function subtree(root: NoteRecord): NoteRecord[] {
  const out: NoteRecord[] = [root];
  for (const child of liveChildren(root.key)) out.push(...subtree(child));
  return out;
}

function isWithin(candidate: NoteRecord | undefined, root: NoteRecord): boolean {
  let at = candidate;
  for (let i = 0; at !== undefined && i < 100; i++) {
    if (at.key === root.key) return true;
    at = at.parent === null ? undefined : mockNotes.notes.get(at.parent);
  }
  return false;
}

/** Removes pages that have been in the trash longer than 30 days. */
function purgeExpired(now = Date.now()): void {
  for (const note of [...mockNotes.notes.values()]) {
    if (note.deletedAt !== null && now - Date.parse(note.deletedAt) > TRASH_DAYS * DAY_MS) {
      mockNotes.notes.delete(note.key);
      emit('purged', note);
    }
  }
}

function findNote(param: string): NoteRecord | undefined {
  const key = decodeURIComponent(param).toUpperCase();
  return (
    mockNotes.notes.get(key) ??
    [...mockNotes.notes.values()].find((n) => n.id === param.toLowerCase())
  );
}

// ---------------------------------------------------------------------------------------------
// Responses
// ---------------------------------------------------------------------------------------------

const forbidden = (detail = 'You can read this page but not change it.') =>
  problem(403, 'forbidden', 'This request was refused', { detail });
const notFound = (what = 'Page') => problem(404, 'not_found', `${what} not found`);
const invalid = (pointer: string, message: string, status = 422) =>
  problem(status, 'validation_failed', 'Invalid request', {
    detail: message,
    errors: [{ pointer, code: 'invalid', message }],
  });

const noStore = { 'Cache-Control': 'no-store' };

function injectedFailure(): Response | undefined {
  const failure = mockNotes.failWrites;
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

/** A string value as is, anything else as the empty string. */
const str = (value: unknown): string => (typeof value === 'string' ? value : '');
const isRecord = (value: unknown): value is Record<string, unknown> =>
  typeof value === 'object' && value !== null && !Array.isArray(value);

interface WriteContext {
  auth: Authed;
  body: Record<string, unknown>;
  request: Request;
}

/**
 * The shared shape of a write: session and CSRF, the body (an object, or absent), the log, the
 * injected failure and delay, and the `Idempotency-Key` replay of a success.
 */
async function write(
  request: Request,
  options: { body?: 'required' | 'optional' | 'none' },
  run: (context: WriteContext) => Response | Promise<Response>,
): Promise<Response> {
  const auth = authenticateUnsafe(request);
  if (auth instanceof Response) return auth;
  const raw = await readBody(request);
  mockNotes.writes.push({
    method: request.method,
    path: new URL(request.url).pathname,
    idempotencyKey: request.headers.get('Idempotency-Key'),
    ifMatch: request.headers.get('If-Match'),
    body: typeof raw === 'symbol' ? undefined : raw,
  });
  if (mockNotes.delayMs > 0) await delay(mockNotes.delayMs);
  const failure = injectedFailure();
  if (failure) return failure;
  const mode = options.body ?? 'optional';
  if (typeof raw === 'symbol' || (raw !== undefined && !isRecord(raw)))
    return invalid('', 'The body must be a JSON object.');
  if (mode === 'required' && raw === undefined) return invalid('', 'The body is required.');
  const body = raw ?? {};
  const userId = auth.session.userId;
  const release = await store.lock(request, userId);
  try {
    const replay = store.replay(request, userId, body);
    if (replay) return replay;
    const response = await run({ auth, body, request });
    return response.ok ? store.remember(request, userId, body, response) : response;
  } finally {
    release();
  }
}

async function read(): Promise<Authed | Response> {
  const auth = authenticate();
  if (mockNotes.delayMs > 0) await delay(mockNotes.delayMs);
  return auth;
}

function changed(
  note: NoteRecord,
  event: string,
  op: 'created' | 'updated' | 'deleted',
  request: Request,
  fields?: string[],
): void {
  const clientKey = request.headers.get('Idempotency-Key');
  commitChange([`entity:${note.key}`, 'collection:notes'], {
    ref: note.key,
    event_type: `notes.note.${event}`,
    op,
    version: note.version,
    ...(fields === undefined ? {} : { fields }),
    ...(clientKey === null ? {} : { client_key: clientKey }),
  });
}

function touch(note: NoteRecord, content = false): void {
  note.version += 1;
  note.updatedAt = new Date().toISOString();
  if (content) note.docVersion += 1;
}

/**
 * What the review gate does to a page (the proposals mock calls these; Notes never imports
 * proposals): an approved `notes.edit` replaces the body and records an edit that names the
 * proposal, and a revert puts the earlier body back.
 */
export function applyProposedEdit(args: {
  noteKey: string;
  proposal: string;
  markdown: string;
  sourceRef: string;
  userId: string;
}): { version: number } | undefined {
  const note = mockNotes.notes.get(args.noteKey);
  if (!note) return undefined;
  const before = markdownOf(note);
  note.markdown = args.markdown;
  touch(note, true);
  mockNotes.edits.push({
    id: `0198f0c0-4100-7000-8000-${String(mockNotes.edits.length + 1).padStart(12, '0')}`,
    noteKey: note.key,
    source_ref: args.sourceRef,
    created_at: new Date().toISOString(),
    summary: {
      changed: Math.max(
        1,
        Math.abs(args.markdown.split('\n\n').length - before.split('\n\n').length),
      ),
      inserted: 0,
      deleted: 0,
    },
    revertable: false,
    reverted_at: null,
    proposal: args.proposal,
    on_behalf_of: args.userId,
  });
  emit('edited', note);
  commitChange([`entity:${note.key}`, 'collection:notes'], {
    ref: note.key,
    event_type: 'notes.note.edited',
    op: 'updated',
    version: note.version,
  });
  return { version: note.version };
}

/** Puts `markdown` back and marks the edit of `proposal` reverted. */
export function revertProposedEdit(noteKey: string, proposal: string, markdown: string): void {
  const note = mockNotes.notes.get(noteKey);
  if (!note) return;
  note.markdown = markdown;
  touch(note, true);
  for (const e of mockNotes.edits)
    if (e.noteKey === noteKey && e.proposal === proposal) e.reverted_at = new Date().toISOString();
  emit('edited', note);
  commitChange([`entity:${note.key}`, 'collection:notes'], {
    ref: note.key,
    event_type: 'notes.edit.reverted',
    op: 'updated',
    version: note.version,
  });
}

// ---------------------------------------------------------------------------------------------
// Validation
// ---------------------------------------------------------------------------------------------

const GRAPHEMES = new Intl.Segmenter('en', { granularity: 'grapheme' });
const graphemeCount = (text: string): number => [...GRAPHEMES.segment(text)].length;
const REF = /^[A-Z]{1,4}-\d+$/;
const MAX_SUBTREE = 1000;

function titleProblem(title: unknown): Response | undefined {
  if (typeof title !== 'string' || title.trim().length < 1 || title.length > 255)
    return invalid('/title', 'Use 1 to 255 characters.');
  return undefined;
}

function iconProblem(icon: unknown): Response | undefined {
  if (icon === null) return undefined;
  if (typeof icon !== 'string' || icon === '' || graphemeCount(icon) !== 1)
    return invalid('/icon', 'Use a single emoji, or null to remove the icon.');
  return undefined;
}

// ---------------------------------------------------------------------------------------------
// Content, outline, edits
// ---------------------------------------------------------------------------------------------

function markdownOf(note: NoteRecord): string {
  return mockNotes.liveMarkdown?.(note.id) ?? note.markdown;
}

function outlineOf(markdown: string) {
  const outline: { id: string; level: number; text: string }[] = [];
  let inFence = false;
  for (const line of markdown.split('\n')) {
    if (line.startsWith('```')) inFence = !inFence;
    const match = inFence ? null : /^(#{1,6})\s+(.*\S)\s*$/.exec(line);
    if (match) {
      outline.push({
        id: `h${String(outline.length + 1).padStart(3, '0')}`,
        level: (match[1] ?? '#').length,
        text: match[2] ?? '',
      });
    }
  }
  return outline;
}

interface EditOp {
  op?: string;
  old?: string;
  new?: string;
  markdown?: string;
  heading?: string;
  section?: string;
  after_block?: string;
}

/** Applies the operations in order; returns the new Markdown or the problems by operation index. */
function applyOps(
  start: string,
  ops: EditOp[],
): { markdown: string } | { problems: { index: number; code: string; message: string }[] } {
  let markdown = start;
  const problems: { index: number; code: string; message: string }[] = [];
  ops.forEach((op, index) => {
    const text = typeof op.markdown === 'string' ? op.markdown.replace(/\s+$/, '') : '';
    switch (op.op) {
      case 'str_replace': {
        const from = op.old ?? '';
        const count = from === '' ? 0 : markdown.split(from).length - 1;
        if (count !== 1) {
          problems.push({
            index,
            code: count === 0 ? 'not_found' : 'ambiguous',
            message:
              count === 0
                ? 'The text to replace was not found.'
                : 'The text appears more than once.',
          });
        } else markdown = markdown.replace(from, () => op.new ?? '');
        break;
      }
      case 'append':
      case 'insert':
        markdown = `${markdown.replace(/\s+$/, '')}\n\n${text}\n`;
        break;
      case 'replace_all':
        markdown = `${text}\n`;
        break;
      case 'replace_section': {
        const lines = markdown.split('\n');
        const at = lines.findIndex(
          (l) => /^#{1,6}\s/.test(l) && l.replace(/^#+\s+/, '') === op.heading,
        );
        if (at < 0) {
          problems.push({ index, code: 'not_found', message: 'The heading was not found.' });
          break;
        }
        const level = (/^#+/.exec(lines[at] ?? '')?.[0] ?? '#').length;
        let end = lines.length;
        for (let i = at + 1; i < lines.length; i++) {
          const m = /^(#{1,6})\s/.exec(lines[i] ?? '');
          if (m && (m[1] ?? '').length <= level) {
            end = i;
            break;
          }
        }
        markdown = [...lines.slice(0, at), ...text.split('\n'), '', ...lines.slice(end)].join('\n');
        break;
      }
      default:
        problems.push({ index, code: 'unknown_op', message: 'Unknown operation.' });
    }
  });
  return problems.length > 0 ? { problems } : { markdown };
}

// ---------------------------------------------------------------------------------------------
// Moves
// ---------------------------------------------------------------------------------------------

const KIND_WORD: Record<SpaceKind, string> = {
  workspace: 'workspace',
  restricted: 'restricted',
  private: 'private',
};

/** Who can see the pages changes unless both spaces are workspace spaces. */
const changesVisibility = (from: SpaceRecord, to: SpaceRecord): boolean =>
  from.id !== to.id && (from.kind !== 'workspace' || to.kind !== 'workspace');

// ---------------------------------------------------------------------------------------------
// Lists
// ---------------------------------------------------------------------------------------------

function readableNotes(userId: string): NoteRecord[] {
  return [...mockNotes.notes.values()].filter((n) => live(n) && roleOfNote(n, userId) !== null);
}

function pageOf(rows: NoteRecord[], params: URLSearchParams, userId: string): Response {
  const raw = params.get('limit');
  const limit = raw === null ? 50 : /^\d+$/.test(raw) ? Number(raw) : NaN;
  if (!Number.isInteger(limit) || limit < 1 || limit > 200)
    return problem(422, 'invalid_query', 'limit must be from 1 to 200');
  const cursor = params.get('cursor');
  const decoded = cursor === null ? 0 : (decodeCursor(cursor) as { offset?: number } | undefined);
  const start = typeof decoded === 'number' ? decoded : (decoded?.offset ?? NaN);
  if (!Number.isInteger(start) || start < 0) return problem(400, 'invalid_query', 'Invalid cursor');
  const slice = rows.slice(start, start + limit);
  return HttpResponse.json(
    {
      items: slice.map((n) => toNoteSummary(n, userId)),
      next_cursor: start + limit < rows.length ? encodeCursor({ offset: start + limit }) : null,
    },
    { headers: noStore },
  );
}

const byUpdated = (a: NoteRecord, b: NoteRecord): number =>
  a.updatedAt < b.updatedAt ? 1 : a.updatedAt > b.updatedAt ? -1 : b.number - a.number;

function matching(rows: NoteRecord[], q: string | null | undefined): NoteRecord[] {
  // `ref:N-1,N-2` is the query language's filter by key (ADR-0004); the rest is the title text.
  const words = (q ?? '').split(/\s+/).filter((word) => word !== '');
  const refs = words
    .filter((word) => word.startsWith('ref:'))
    .map((word) => new Set(word.slice('ref:'.length).toUpperCase().split(',')));
  const needle = words
    .filter((word) => !word.startsWith('ref:'))
    .join(' ')
    .toLowerCase();
  return rows.filter(
    (n) => refs.every((keys) => keys.has(n.key)) && n.title.toLowerCase().includes(needle),
  );
}

// ---------------------------------------------------------------------------------------------
// Handlers
// ---------------------------------------------------------------------------------------------

function resolved(note: NoteRecord): ResolvedRefDto {
  return {
    ref: note.key,
    canonical_ref: note.key,
    id: note.id,
    module: 'notes',
    entity_type: 'note',
    title: note.title,
    chip_state: null,
    state: 'active',
    url: `/notes/${note.key}`,
  };
}

/** Read access to a page by the URL's key; the response for the failures. */
function readable(auth: Authed, param: string, options: { trashed?: boolean } = {}) {
  purgeExpired();
  const note = findNote(param);
  if (!note || roleOfNote(note, auth.session.userId) === null) return notFound();
  if (!live(note) && options.trashed !== true) return notFound();
  return note;
}

/** A live page the user can read, as the ref resolver answers it (also used by the comments mock). */
export function resolveMockNote(ref: string, userId: string): ResolvedRefDto | undefined {
  const note = mockNotes.notes.get(ref.toUpperCase());
  if (!note || !live(note) || roleOfNote(note, userId) === null) return undefined;
  return resolved(note);
}

const isShareRole = (value: unknown): value is ShareRole =>
  value === 'viewer' || value === 'commenter' || value === 'editor';

const toShare = (share: ShareRecord) => ({
  user_id: share.userId,
  role: share.role,
  created_at: share.at,
  created_by: share.by,
});

/** A page whose sharing the caller may change: the space's admins and a private page's owner. */
function manageable(auth: Authed, param: string): NoteRecord | Response {
  const note = readable(auth, param);
  if (note instanceof Response) return note;
  return roleIn(spaceOf(note), auth.session.userId) === 'admin'
    ? note
    : forbidden('You cannot change who this page is shared with.');
}

/** Open editors take the new roles; the frame has no version, so every client reads the page again. */
function sharingChanged(note: NoteRecord, event: string, request: Request): void {
  emit('shared', note);
  const clientKey = request.headers.get('Idempotency-Key');
  for (const page of subtree(note)) {
    commitChange([`entity:${page.key}`, 'collection:notes'], {
      ref: page.key,
      event_type: `notes.note.${event}`,
      op: 'updated',
      ...(clientKey === null ? {} : { client_key: clientKey }),
    });
  }
}

export const noteHandlers: HttpHandler[] = [
  // The module's refs for the peek and the palette; every other ref falls through to the shell's.
  http.get<{ ref: string }>('/api/v1/refs/:ref', ({ params }) => {
    const auth = authenticate();
    if (auth instanceof Response) return undefined;
    const answer = resolveMockNote(params.ref, auth.session.userId);
    return answer ? HttpResponse.json(answer, { headers: noStore }) : undefined;
  }),

  // --- spaces ---------------------------------------------------------------------------------
  http.get('/api/v1/notes/spaces', async () => {
    const auth = await read();
    if (auth instanceof Response) return auth;
    return HttpResponse.json(
      { items: visibleSpaces(auth.session.userId).map((s) => toSpace(s, auth.session.userId)) },
      { headers: noStore },
    );
  }),

  http.post('/api/v1/notes/spaces', ({ request }) =>
    write(request, { body: 'required' }, ({ auth, body }) => {
      const userId = auth.session.userId;
      const name = typeof body['name'] === 'string' ? body['name'].trim() : '';
      if (name.length < 1 || name.length > 100) return invalid('/name', 'Use 1 to 100 characters.');
      const kind = body['kind'];
      if (kind !== 'workspace' && kind !== 'restricted')
        return invalid('/kind', 'Use workspace or restricted.');
      if (kind === 'workspace' && findMockUser(userId)?.role !== 'admin')
        return forbidden('Only admins create workspace spaces.');
      const role = body['default_role'];
      if (
        role !== undefined &&
        role !== null &&
        !['viewer', 'commenter', 'editor'].includes(str(role))
      )
        return invalid('/default_role', 'Use viewer, commenter or editor.');
      const icon = body['icon'];
      if (icon !== undefined && icon !== null) {
        const bad = iconProblem(icon);
        if (bad) return bad;
      }
      const last = [...mockNotes.spaces.values()]
        .filter((s) => s.kind !== 'private')
        .map((s) => s.rank)
        .sort()
        .at(-1);
      const now = new Date().toISOString();
      const space: SpaceRecord = {
        id: uuid('1000', mockNotes.spaces.size + 100),
        name,
        icon: typeof icon === 'string' ? icon : null,
        kind,
        owner_id: null,
        rank: rankBetween(last),
        default_role: (role as SpaceRole | null | undefined) ?? 'editor',
        default_agent_policy:
          (body['default_agent_policy'] as
            SpaceRecord['default_agent_policy'] | null | undefined) ?? 'direct',
        members: new Map(kind === 'restricted' ? [[userId, 'admin']] : []),
        version: 1,
        created_at: now,
        updated_at: now,
        archived_at: null,
      };
      mockNotes.spaces.set(space.id, space);
      commitChange(['collection:notes'], {
        ref: `notes_space:${space.id}`,
        event_type: 'notes.space.created',
        op: 'created',
        version: 1,
      });
      return HttpResponse.json(toSpace(space, userId), { status: 201 });
    }),
  ),

  http.get<{ id: string }>('/api/v1/notes/spaces/:id/tree', async ({ params }) => {
    const auth = await read();
    if (auth instanceof Response) return auth;
    purgeExpired();
    ensurePrivateSpace(auth.session.userId);
    const space = mockNotes.spaces.get(params.id);
    if (!space || roleIn(space, auth.session.userId) === null) return notFound('Space');
    const items: ReturnType<typeof treeNode>[] = [];
    const walk = (parent: string | null) => {
      for (const n of siblings(space.id, parent)) {
        items.push(treeNode(n, auth.session.userId));
        walk(n.key);
      }
    };
    walk(null);
    return HttpResponse.json({ items }, { headers: noStore });
  }),

  http.get<{ id: string }>('/api/v1/notes/spaces/:id/members', async ({ params }) => {
    const auth = await read();
    if (auth instanceof Response) return auth;
    const space = mockNotes.spaces.get(params.id);
    if (!space || roleIn(space, auth.session.userId) === null) return notFound('Space');
    const items =
      space.kind === 'private'
        ? []
        : [...space.members].map(([user_id, role]) => ({
            user_id,
            role,
            created_at: space.created_at,
            created_by: user_id,
          }));
    return HttpResponse.json({ items }, { headers: noStore });
  }),

  http.patch<{ id: string }>('/api/v1/notes/spaces/:id', ({ params, request }) =>
    write(request, { body: 'required' }, ({ auth, body }) => {
      const userId = auth.session.userId;
      const space = mockNotes.spaces.get(params.id);
      const role = space ? roleIn(space, userId) : null;
      if (!space || role === null) return notFound('Space');
      if (role !== 'admin') return forbidden('Only space admins change a space.');
      if ('name' in body) {
        const name = typeof body['name'] === 'string' ? body['name'].trim() : '';
        if (name.length < 1 || name.length > 100)
          return invalid('/name', 'Use 1 to 100 characters.');
        space.name = name;
      }
      if ('icon' in body) {
        const bad = iconProblem(body['icon']);
        if (bad) return bad;
        space.icon = body['icon'] as string | null;
      }
      if ('default_role' in body) {
        if (!['viewer', 'commenter', 'editor'].includes(str(body['default_role'])))
          return invalid('/default_role', 'Use viewer, commenter or editor.');
        space.default_role = body['default_role'] as SpaceRole;
      }
      if ('default_agent_policy' in body) {
        if (!['direct', 'review', 'read_only'].includes(str(body['default_agent_policy'])))
          return invalid('/default_agent_policy', 'Use direct, review or read_only.');
        space.default_agent_policy = body[
          'default_agent_policy'
        ] as SpaceRecord['default_agent_policy'];
      }
      space.version += 1;
      space.updated_at = new Date().toISOString();
      commitChange(['collection:notes'], {
        ref: `notes_space:${space.id}`,
        event_type: 'notes.space.updated',
        op: 'updated',
        version: space.version,
      });
      return HttpResponse.json(toSpace(space, userId));
    }),
  ),

  // --- lists ----------------------------------------------------------------------------------
  http.get('/api/v1/notes/trash', async () => {
    const auth = await read();
    if (auth instanceof Response) return auth;
    purgeExpired();
    const userId = auth.session.userId;
    // The roots of the trash batches: a page whose parent went into the trash with it is not one.
    const rows = [...mockNotes.notes.values()]
      .filter((n) => !live(n) && roleOfNote(n, userId) !== null)
      .filter((n) => {
        const parent = n.parent === null ? undefined : mockNotes.notes.get(n.parent);
        return !parent || parent.trashBatch !== n.trashBatch;
      })
      .sort((a, b) => ((a.deletedAt ?? '') < (b.deletedAt ?? '') ? 1 : -1));
    // The server answers the whole trash at once: no `limit`, no cursor (`TrashList`).
    return HttpResponse.json({ items: rows.map(toTrashed) }, { headers: noStore });
  }),

  http.get('/api/v1/notes', async ({ request }) => {
    const auth = await read();
    if (auth instanceof Response) return auth;
    purgeExpired();
    const params = listParams(request, ['q', 'limit', 'cursor', 'space', 'parent']);
    if (params instanceof Response) return params;
    let rows = readableNotes(auth.session.userId);
    const space = params.get('space');
    if (space !== null) rows = rows.filter((n) => n.spaceId === space);
    const parent = params.get('parent');
    if (parent !== null) rows = rows.filter((n) => n.parent === parent.toUpperCase());
    return pageOf(matching(rows, params.get('q')).sort(byUpdated), params, auth.session.userId);
  }),

  http.post('/api/v1/notes\\:query', ({ request }) =>
    write(request, { body: 'optional' }, ({ auth, body }) => {
      purgeExpired();
      const rows = matching(
        readableNotes(auth.session.userId),
        typeof body['q'] === 'string' ? body['q'] : null,
      ).sort(byUpdated);
      const params = new URLSearchParams();
      if (typeof body['limit'] === 'number') params.set('limit', String(body['limit']));
      if (typeof body['cursor'] === 'string') params.set('cursor', body['cursor']);
      return pageOf(rows, params, auth.session.userId);
    }),
  ),

  // --- sharing (NTS-FR-91) --------------------------------------------------------------------
  http.get('/api/v1/notes/shared', async () => {
    const auth = await read();
    if (auth instanceof Response) return auth;
    purgeExpired();
    const userId = auth.session.userId;
    const mine = (note: NoteRecord): boolean => spaceOf(note).owner_id === userId;
    const rows = readableNotes(userId).filter((n) =>
      mine(n) ? sharesReaching(n).length > 0 : roleIn(spaceOf(n), userId) === null,
    );
    const listed = new Set(rows.map((n) => n.key));
    return HttpResponse.json(
      {
        pages: rows.map((note) => {
          const own = (mockNotes.shares.get(note.key) ?? [])
            .filter((share) => mine(note) || share.userId === userId)
            .sort((a, b) => (a.at < b.at ? 1 : -1))[0];
          return {
            id: note.id,
            key: note.key,
            title: note.title,
            icon: note.icon,
            parent: note.parent !== null && listed.has(note.parent) ? note.parent : null,
            rank: note.rank,
            child_count: liveChildren(note.key).length,
            space_id: note.spaceId,
            role: roleOfNote(note, userId) ?? 'viewer',
            mine: mine(note),
            share: own ? { by: own.by, at: own.at, people: shareCount(note) } : null,
          };
        }),
      },
      { headers: noStore },
    );
  }),

  http.get<{ key: string }>('/api/v1/notes/:key/shares', async ({ params }) => {
    const auth = await read();
    if (auth instanceof Response) return auth;
    const note = readable(auth, params.key);
    if (note instanceof Response) return note;
    const userId = auth.session.userId;
    const space = spaceOf(note);
    return HttpResponse.json(
      {
        items: sharesReaching(note).map(({ share, from }) => ({
          ...toShare(share),
          inherited: from !== note,
          // The page above is named only to those who can open it.
          from:
            from !== note && roleOfNote(from, userId) !== null
              ? { key: from.key, title: from.title }
              : null,
        })),
        can_manage: roleIn(space, userId) === 'admin',
        private_owner_id: space.owner_id,
      },
      { headers: noStore },
    );
  }),

  http.post<{ key: string }>('/api/v1/notes/:key/shares', ({ params, request }) =>
    write(request, { body: 'required' }, ({ auth, body, request: req }) => {
      const note = manageable(auth, params.key);
      if (note instanceof Response) return note;
      const role = body['role'];
      if (!isShareRole(role)) return invalid('/role', 'Use viewer, commenter or editor.', 400);
      const userId = str(body['user_id']);
      const person = findMockUser(userId);
      const refuse = (code: string, message: string) =>
        problem(422, 'validation_failed', 'Invalid request', {
          detail: message,
          errors: [{ pointer: '/user_id', code, message }],
        });
      if (person?.status !== 'active') return refuse('unknown_user', 'There is no such person.');
      if (person.role === 'guest') return refuse('guest', 'A page cannot be shared with a guest.');
      if (userId === auth.session.userId || userId === spaceOf(note).owner_id)
        return refuse('has_access', 'This person already has the page.');
      const shares = mockNotes.shares.get(note.key) ?? [];
      if (shares.some((share) => share.userId === userId))
        return problem(409, 'conflict', 'Already shared', {
          detail: 'The page is already shared with this person.',
        });
      const share: ShareRecord = {
        userId,
        role,
        at: new Date().toISOString(),
        by: auth.session.userId,
      };
      mockNotes.shares.set(note.key, [...shares, share]);
      sharingChanged(note, 'shared', req);
      return HttpResponse.json(
        { ...toShare(share), inherited: false, from: null },
        { status: 201 },
      );
    }),
  ),

  http.patch<{ key: string; user_id: string }>(
    '/api/v1/notes/:key/shares/:user_id',
    ({ params, request }) =>
      write(request, { body: 'required' }, ({ auth, body, request: req }) => {
        const note = manageable(auth, params.key);
        if (note instanceof Response) return note;
        const role = body['role'];
        if (!isShareRole(role)) return invalid('/role', 'Use viewer, commenter or editor.', 400);
        const share = mockNotes.shares.get(note.key)?.find((s) => s.userId === params.user_id);
        if (!share) return notFound('Share');
        share.role = role;
        sharingChanged(note, 'share_role_changed', req);
        return HttpResponse.json({ ...toShare(share), inherited: false, from: null });
      }),
  ),

  http.delete<{ key: string; user_id: string }>(
    '/api/v1/notes/:key/shares/:user_id',
    ({ params, request }) =>
      write(request, { body: 'none' }, ({ auth, request: req }) => {
        const note = manageable(auth, params.key);
        if (note instanceof Response) return note;
        const shares = mockNotes.shares.get(note.key) ?? [];
        const left = shares.filter((share) => share.userId !== params.user_id);
        if (left.length === shares.length) return notFound('Share');
        mockNotes.shares.set(note.key, left);
        sharingChanged(note, 'unshared', req);
        return new HttpResponse(null, { status: 204 });
      }),
  ),

  // --- create ---------------------------------------------------------------------------------
  http.post('/api/v1/notes', ({ request }) =>
    write(request, { body: 'required' }, ({ auth, body, request: req }) => {
      const userId = auth.session.userId;
      ensurePrivateSpace(userId);
      const space =
        typeof body['space_id'] === 'string' ? mockNotes.spaces.get(body['space_id']) : undefined;
      const under = typeof body['parent'] === 'string' ? findNote(body['parent']) : undefined;
      const place = space && (under ? roleOfNote(under, userId) : roleIn(space, userId));
      if (!space || !place) return notFound('Space');
      if (!canWrite(place)) return forbidden('You cannot add pages to this space.');
      const title = body['title'] ?? 'Untitled';
      const badTitle = titleProblem(title);
      if (badTitle) return badTitle;
      if (body['icon'] !== undefined && body['icon'] !== null) {
        const bad = iconProblem(body['icon']);
        if (bad) return bad;
      }
      let parent: string | null = null;
      if (body['parent'] !== undefined && body['parent'] !== null) {
        const parentNote = findNote(str(body['parent']));
        if (!parentNote || !live(parentNote) || parentNote.spaceId !== space.id)
          return invalid('/parent', 'The parent must be a page of the same space.');
        parent = parentNote.key;
      }
      const attachTo = body['attach_to'] ?? [];
      if (
        !Array.isArray(attachTo) ||
        attachTo.length > 20 ||
        attachTo.some((r) => typeof r !== 'string' || !REF.test(r.toUpperCase()))
      )
        return invalid('/attach_to', 'Use up to 20 valid refs.');
      // Like the backend's `initial_document`: no Markdown means one empty paragraph.
      const markdown = body['markdown'] ?? '';
      if (typeof markdown !== 'string' || markdown.length > 1_000_000)
        return invalid('/markdown', 'Use up to 1 MB of Markdown.');
      const sibs = siblings(space.id, parent);
      let rank: string;
      const before =
        typeof body['before'] === 'string' ? sibs.findIndex((n) => n.key === body['before']) : -2;
      const after =
        typeof body['after'] === 'string' ? sibs.findIndex((n) => n.key === body['after']) : -2;
      if (before === -1 || after === -1) return invalid('/after', 'The anchor is not a sibling.');
      if (before >= 0) rank = rankBetween(sibs[before - 1]?.rank, sibs[before]?.rank);
      else if (after >= 0) rank = rankBetween(sibs[after]?.rank, sibs[after + 1]?.rank);
      else rank = rankBetween(sibs.at(-1)?.rank);
      const number = mockNotes.nextNumber;
      mockNotes.nextNumber += 1;
      const now = new Date().toISOString();
      const note: NoteRecord = {
        id: uuid('2000', number),
        number,
        key: `N-${String(number)}`,
        spaceId: space.id,
        parent,
        rank,
        title: str(title).trim(),
        icon: (body['icon'] as string | null | undefined) ?? null,
        ownerId: userId,
        agentPolicy: null,
        version: 1,
        docVersion: 1,
        createdAt: now,
        updatedAt: now,
        createdByAgent: false,
        attached: (attachTo as string[]).map((r) => r.toUpperCase()),
        markdown,
        deletedAt: null,
        deletedBy: null,
        trashBatch: null,
      };
      mockNotes.notes.set(note.key, note);
      for (const target of note.attached) addLink(note, target);
      emit('created', note);
      if (parent !== null) scheduleChildBlock(note.key);
      changed(note, 'created', 'created', req);
      return HttpResponse.json(toNote(note, auth.session.userId), {
        status: 201,
        headers: { Location: `/api/v1/notes/${note.key}`, ...etag(note.version) },
      });
    }),
  ),

  // --- one page -------------------------------------------------------------------------------
  http.get<{ key: string }>('/api/v1/notes/:key/content', async ({ params, request }) => {
    const auth = await read();
    if (auth instanceof Response) return auth;
    const note = readable(auth, params.key);
    if (note instanceof Response) return note;
    const query = listParams(request, ['format', 'block_ids', 'section', 'min_version', 'cursor']);
    if (query instanceof Response) return query;
    const format = query.get('format') ?? 'markdown';
    if (format !== 'markdown' && format !== 'prosemirror')
      return invalid('/format', 'Use markdown or prosemirror.', 400);
    if (format === 'prosemirror' && query.has('cursor'))
      return invalid('/cursor', 'The ProseMirror format takes no cursor.');
    const markdown = markdownOf(note);
    const section = query.get('section');
    let body = markdown;
    if (section !== null) {
      const lines = markdown.split('\n');
      const at = lines.findIndex((l) => /^#{1,6}\s/.test(l) && l.replace(/^#+\s+/, '') === section);
      if (at < 0) return notFound('Section');
      const level = (/^#+/.exec(lines[at] ?? '')?.[0] ?? '#').length;
      let end = lines.length;
      for (let i = at + 1; i < lines.length; i++) {
        const m = /^(#{1,6})\s/.exec(lines[i] ?? '');
        if (m && (m[1] ?? '').length <= level) {
          end = i;
          break;
        }
      }
      body = lines.slice(at, end).join('\n');
    }
    return HttpResponse.json(
      {
        doc_version: note.docVersion,
        format,
        body: format === 'markdown' ? body : parseMarkdown(body),
        outline: outlineOf(markdown),
        truncated: false,
        next_cursor: null,
      },
      { headers: etag(note.version) },
    );
  }),

  http.get<{ key: string }>('/api/v1/notes/:key/export', async ({ params }) => {
    const auth = await read();
    if (auth instanceof Response) return auth;
    const note = readable(auth, params.key);
    if (note instanceof Response) return note;
    const owner = findMockUser(note.ownerId)?.user.display_name ?? 'Unknown';
    const front = [
      '---',
      `key: ${note.key}`,
      `title: ${JSON.stringify(note.title)}`,
      ...(roleIn(spaceOf(note), auth.session.userId) === null
        ? []
        : [`space: ${JSON.stringify(spaceOf(note).name)}`]),
      `owner: ${JSON.stringify(owner)}`,
      `attached: [${note.attached.join(', ')}]`,
      `updated: ${note.updatedAt}`,
      '---',
      '',
    ].join('\n');
    return new HttpResponse(`${front}\n${markdownOf(note)}`, {
      headers: {
        'Content-Type': 'text/markdown; charset=utf-8',
        'Content-Disposition': `attachment; filename="${note.key}.md"`,
      },
    });
  }),

  http.get<{ key: string }>('/api/v1/notes/:key/edits', async ({ params }) => {
    const auth = await read();
    if (auth instanceof Response) return auth;
    const note = readable(auth, params.key);
    if (note instanceof Response) return note;
    const items = mockNotes.edits
      .filter((e) => e.noteKey === note.key)
      .sort((a, b) => (a.created_at < b.created_at ? 1 : -1))
      .map((e) => ({
        id: e.id,
        source_ref: e.source_ref,
        created_at: e.created_at,
        summary: e.summary,
        revertable: e.revertable,
        reverted_at: e.reverted_at,
        proposal: e.proposal ?? null,
        on_behalf_of: e.on_behalf_of ?? null,
      }));
    return HttpResponse.json({ items }, { headers: noStore });
  }),

  http.post<{ key: string; edit_id: string }>(
    '/api/v1/notes/:key/edits/:edit_id\\:revert',
    ({ params, request }) =>
      write(request, { body: 'none' }, ({ auth }) => {
        const note = readable(auth, params.key);
        if (note instanceof Response) return note;
        if (!canWrite(roleOfNote(note, auth.session.userId))) return forbidden();
        const edit = mockNotes.edits.find((e) => e.noteKey === note.key && e.id === params.edit_id);
        if (!edit) return notFound('Edit');
        if (edit.proposal != null)
          return problem(409, 'conflict', 'Applied through a proposal', {
            detail: `The edit came through ${edit.proposal}; revert it from the review.`,
          });
        if (edit.reverted_at !== null)
          return problem(409, 'conflict', 'Already reverted', {
            detail: 'the edit was reverted already',
          });
        if (mockNotes.revertConflict) {
          return HttpResponse.json({
            reverted: 0,
            conflicts: [
              {
                block_id: 'blk0000001',
                markdown: 'Someone changed this paragraph after the edit.',
              },
            ],
          });
        }
        edit.reverted_at = new Date().toISOString();
        touch(note, true);
        emit('edited', note);
        changed(note, 'edited', 'updated', request);
        commitChange([`entity:${note.key}`], {
          ref: note.key,
          event_type: 'notes.edit.reverted',
          op: 'updated',
          version: note.version,
        });
        return HttpResponse.json({ reverted: 1, conflicts: [] });
      }),
  ),

  http.post<{ key: string }>('/api/v1/notes/:key\\:edit', ({ params, request }) =>
    write(request, { body: 'required' }, ({ auth, body, request: req }) => {
      const note = readable(auth, params.key);
      if (note instanceof Response) return note;
      if (!canWrite(roleOfNote(note, auth.session.userId))) return forbidden();
      const ops = body['ops'];
      if (!Array.isArray(ops) || ops.length < 1 || ops.length > 20 || !ops.every(isRecord))
        return invalid('/ops', 'Send 1 to 20 operations.');
      if (typeof body['base_version'] === 'number' && body['base_version'] !== note.docVersion)
        return problem(409, 'conflict', 'The page changed', {
          detail: 'Re-read the page and try again.',
        });
      const result = applyOps(markdownOf(note), ops);
      if ('problems' in result)
        return problem(422, 'validation_failed', 'Operations cannot be applied', {
          errors: result.problems.map((p) => ({
            pointer: `/ops/${String(p.index)}`,
            code: p.code,
            message: p.message,
          })),
        });
      if (body['mode'] === 'propose') {
        return HttpResponse.json({
          status: 'proposed',
          doc_version: null,
          summary: null,
          changed_markdown: null,
          agent_edit_id: null,
          proposal: 'PC-12',
        });
      }
      note.markdown = result.markdown;
      touch(note, true);
      emit('edited', note);
      changed(note, 'edited', 'updated', req);
      return HttpResponse.json({
        status: 'applied',
        doc_version: note.docVersion,
        summary: { changed: ops.length, inserted: 0, deleted: 0 },
        changed_markdown: null,
        agent_edit_id: null,
        proposal: null,
      });
    }),
  ),

  http.post<{ key: string }>('/api/v1/notes/:key\\:move', ({ params, request }) =>
    write(request, { body: 'optional' }, ({ auth, body, request: req }) => {
      const userId = auth.session.userId;
      ensurePrivateSpace(userId);
      const note = readable(auth, params.key);
      if (note instanceof Response) return note;
      const from = spaceOf(note);
      if (!canWrite(roleIn(from, userId))) return forbidden();
      let to = from;
      if (body['space_id'] !== undefined) {
        const target =
          typeof body['space_id'] === 'string' ? mockNotes.spaces.get(body['space_id']) : undefined;
        if (!target || roleIn(target, userId) === null) return notFound('Space');
        if (!canWrite(roleIn(target, userId)))
          return forbidden('You cannot add pages to that space.');
        to = target;
      }
      let parent: string | null;
      if (body['parent'] === undefined) parent = to.id === from.id ? note.parent : null;
      else if (body['parent'] === null) parent = null;
      else {
        const parentNote = findNote(str(body['parent']));
        if (!parentNote || !live(parentNote) || parentNote.spaceId !== to.id)
          return invalid('/parent', 'The parent must be a page of the target space.');
        if (isWithin(parentNote, note))
          return invalid('/parent', 'A page cannot move under itself or its descendants.');
        parent = parentNote.key;
      }
      const moving = subtree(note);
      if (moving.length > MAX_SUBTREE)
        return invalid('/', `A move takes at most ${String(MAX_SUBTREE)} pages.`);
      if (changesVisibility(from, to) && body['confirm_visibility_change'] !== true) {
        return problem(409, 'conflict', 'Confirm the change of visibility', {
          detail: `Moving ${String(moving.length)} ${moving.length === 1 ? 'page' : 'pages'} from the ${KIND_WORD[from.kind]} space ${from.name} to the ${KIND_WORD[to.kind]} space ${to.name} changes who can see ${moving.length === 1 ? 'it' : 'them'}. Send confirm_visibility_change to continue.`,
        });
      }
      const above = (key: string | null): string => {
        const page = key === null ? undefined : mockNotes.notes.get(key);
        return page
          ? sharesReaching(page)
              .map(({ share, from: at }) => `${at.key}/${share.userId}`)
              .join()
          : '';
      };
      if (
        to.id === from.id &&
        above(parent) !== above(note.parent) &&
        body['confirm_visibility_change'] !== true
      ) {
        return problem(409, 'conflict', 'Confirm the change of visibility', {
          detail:
            'This move changes who can open the page, because pages above it are shared with people. Send confirm_visibility_change to continue.',
        });
      }
      const sibs = siblings(to.id, parent).filter((n) => n.key !== note.key);
      let rank: string;
      const before =
        typeof body['before'] === 'string' ? sibs.findIndex((n) => n.key === body['before']) : -2;
      const after =
        typeof body['after'] === 'string' ? sibs.findIndex((n) => n.key === body['after']) : -2;
      if (before === -1 || after === -1) return invalid('/after', 'The anchor is not a sibling.');
      if (before >= 0) rank = rankBetween(sibs[before - 1]?.rank, sibs[before]?.rank);
      else if (after >= 0) rank = rankBetween(sibs[after]?.rank, sibs[after + 1]?.rank);
      else rank = rankBetween(sibs.at(-1)?.rank);
      note.parent = parent;
      note.rank = rank;
      for (const page of moving) {
        page.spaceId = to.id;
        touch(page);
      }
      emit('moved', note);
      changed(note, 'moved', 'updated', req, ['space', 'parent', 'rank']);
      for (const page of moving.slice(1)) changed(page, 'moved', 'updated', req, ['space']);
      return HttpResponse.json(toNote(note, auth.session.userId), { headers: etag(note.version) });
    }),
  ),

  http.post<{ key: string }>('/api/v1/notes/:key\\:restore', ({ params, request }) =>
    write(request, { body: 'none' }, ({ auth, request: req }) => {
      const userId = auth.session.userId;
      purgeExpired();
      const note = findNote(params.key);
      if (!note || roleOfNote(note, userId) === null) return notFound();
      if (live(note)) return problem(409, 'conflict', 'Not in the trash');
      if (!canWrite(roleOfNote(note, userId))) return forbidden();
      const batch = [...mockNotes.notes.values()].filter((n) => n.trashBatch === note.trashBatch);
      // The root keeps its parent only while that parent is live in the same space; it goes last.
      const parent = note.parent === null ? undefined : mockNotes.notes.get(note.parent);
      const droppedParent =
        note.parent !== null && !(parent && live(parent) && parent.spaceId === note.spaceId);
      if (droppedParent) note.parent = null;
      // After its former previous sibling when that one is live in the group, else last (WK2a D4).
      const group = siblings(note.spaceId, note.parent);
      const previous = droppedParent ? undefined : group.filter((n) => n.rank < note.rank).at(-1);
      const next = previous === undefined ? undefined : group[group.indexOf(previous) + 1];
      note.rank =
        previous === undefined
          ? rankBetween(group.at(-1)?.rank)
          : rankBetween(previous.rank, next?.rank);
      for (const page of batch) {
        page.deletedAt = null;
        page.deletedBy = null;
        page.trashBatch = null;
        touch(page);
      }
      emit('restored', note);
      changed(note, 'restored', 'updated', req);
      for (const page of batch) if (page !== note) changed(page, 'restored', 'updated', req);
      return HttpResponse.json(toNote(note, auth.session.userId), { headers: etag(note.version) });
    }),
  ),

  http.post<{ key: string }>('/api/v1/notes/:key\\:attach', ({ params, request }) =>
    write(request, { body: 'required' }, ({ auth, body, request: req }) => {
      const note = readable(auth, params.key);
      if (note instanceof Response) return note;
      if (!canWrite(roleOfNote(note, auth.session.userId))) return forbidden();
      const target = typeof body['target'] === 'string' ? body['target'].toUpperCase() : '';
      if (!REF.test(target)) return invalid('/target', 'Use a ref such as T-205.');
      if (!note.attached.includes(target)) {
        if (note.attached.length >= 20)
          return invalid('/target', 'A page attaches to at most 20 refs.');
        note.attached.push(target);
        addLink(note, target);
        touch(note);
        changed(note, 'attached', 'updated', req, ['attached']);
      }
      return HttpResponse.json(toNote(note, auth.session.userId), { headers: etag(note.version) });
    }),
  ),

  http.post<{ key: string }>('/api/v1/notes/:key\\:detach', ({ params, request }) =>
    write(request, { body: 'required' }, ({ auth, body, request: req }) => {
      const note = readable(auth, params.key);
      if (note instanceof Response) return note;
      if (!canWrite(roleOfNote(note, auth.session.userId))) return forbidden();
      const target = typeof body['target'] === 'string' ? body['target'].toUpperCase() : '';
      if (!REF.test(target)) return invalid('/target', 'Use a ref such as T-205.');
      if (note.attached.includes(target)) {
        note.attached = note.attached.filter((r) => r !== target);
        removeLink(note, target);
        touch(note);
        changed(note, 'detached', 'updated', req, ['attached']);
      }
      return HttpResponse.json(toNote(note, auth.session.userId), { headers: etag(note.version) });
    }),
  ),

  http.get<{ key: string }>('/api/v1/notes/:key', async ({ params }) => {
    const auth = await read();
    if (auth instanceof Response) return auth;
    // A trashed page is a `404` here, as on the server (`Life::Live`); an open page learns it was
    // trashed from the collaboration socket's `closed{trashed}`.
    const note = readable(auth, params.key);
    if (note instanceof Response) return note;
    return HttpResponse.json(toNote(note, auth.session.userId), {
      headers: { ...etag(note.version), ...noStore },
    });
  }),

  http.patch<{ key: string }>('/api/v1/notes/:key', ({ params, request }) =>
    write(request, { body: 'required' }, ({ auth, body, request: req }) => {
      const note = readable(auth, params.key);
      if (note instanceof Response) return note;
      if (!canWrite(roleOfNote(note, auth.session.userId))) return forbidden();
      // `NotePatchBody` denies unknown members and takes no `null` title (`400 malformed_request`).
      const allowed = ['title', 'icon', 'agent_policy', 'expected_version'];
      if (Object.keys(body).some((k) => !allowed.includes(k)) || body['title'] === null)
        return problem(400, 'malformed_request', 'The request body is malformed');
      const ifMatch = req.headers.get('If-Match');
      if (ifMatch !== null && ifMatch.replaceAll('"', '') !== String(note.version))
        return problem(412, 'version_conflict', 'This changed since it was read', {
          current_version: note.version,
          current: toNote(note, auth.session.userId),
        });
      const fields: string[] = [];
      if ('title' in body) {
        const bad = titleProblem(body['title']);
        if (bad) return bad;
        fields.push('title');
      }
      if ('icon' in body) {
        const bad = iconProblem(body['icon']);
        if (bad) return bad;
        fields.push('icon');
      }
      if ('agent_policy' in body) {
        // WK2a: setting the page's policy is the space admin's or the owner's call.
        if (
          roleIn(spaceOf(note), auth.session.userId) !== 'admin' &&
          (note.ownerId !== auth.session.userId ||
            roleIn(spaceOf(note), auth.session.userId) === null)
        )
          return forbidden('Only the page owner or a space admin sets the agent policy.');
        if (
          body['agent_policy'] !== null &&
          !['direct', 'review', 'read_only'].includes(str(body['agent_policy']))
        )
          return invalid('/agent_policy', 'Use direct, review, read_only or null.');
        fields.push('agent_policy');
      }
      if ('title' in body) note.title = str(body['title']).trim();
      if ('icon' in body) note.icon = body['icon'] as string | null;
      if ('agent_policy' in body)
        note.agentPolicy = body['agent_policy'] as NoteRecord['agentPolicy'];
      touch(note);
      changed(note, 'updated', 'updated', req, fields);
      return HttpResponse.json(toNote(note, auth.session.userId), { headers: etag(note.version) });
    }),
  ),

  http.delete<{ key: string }>('/api/v1/notes/:key', ({ params, request }) =>
    write(request, { body: 'none' }, ({ auth, request: req }) => {
      const note = readable(auth, params.key);
      if (note instanceof Response) return note;
      if (!canWrite(roleIn(spaceOf(note), auth.session.userId)))
        return forbidden('Moving a page to the trash needs a role in its space.');
      const pages = subtree(note);
      if (pages.length > MAX_SUBTREE)
        return invalid('/', `Trashing takes at most ${String(MAX_SUBTREE)} pages.`);
      const batch = `batch-${String(note.number)}-${String(Date.now())}`;
      const now = new Date().toISOString();
      for (const page of pages) {
        page.deletedAt = now;
        page.deletedBy = auth.session.userId;
        page.trashBatch = batch;
        touch(page);
      }
      emit('trashed', note);
      changed(note, 'trashed', 'deleted', req);
      for (const page of pages.slice(1)) changed(page, 'trashed', 'deleted', req);
      return new HttpResponse(null, { status: 204 });
    }),
  ),
];

function treeNode(note: NoteRecord, userId: string) {
  return {
    id: note.id,
    key: note.key,
    title: note.title,
    icon: note.icon,
    parent: note.parent,
    rank: note.rank,
    child_count: liveChildren(note.key).length,
    shared: (mockNotes.shares.get(note.key) ?? []).length > 0,
    role: roleOfNote(note, userId) ?? 'viewer',
  };
}

/** The "attached" link of the target's backlinks (`GET /refs/{ref}/links`). */
function addLink(note: NoteRecord, target: string): void {
  const incoming = mockLinks.incoming.get(target) ?? [];
  if (!incoming.some((i) => i.kind === 'attached' && i.other.ref === note.key)) {
    mockLinks.incoming.set(target, [
      mockLinkItem(note.key, 'attached', {
        other: {
          ref: note.key,
          id: note.id,
          module: 'notes',
          entity_type: 'note',
          title: note.title,
          chip_state: null,
          state: 'active',
        },
      }),
      ...incoming,
    ]);
  }
}

function removeLink(note: NoteRecord, target: string): void {
  const incoming = mockLinks.incoming.get(target);
  if (incoming)
    mockLinks.incoming.set(
      target,
      incoming.filter((i) => !(i.kind === 'attached' && i.other.ref === note.key)),
    );
}
