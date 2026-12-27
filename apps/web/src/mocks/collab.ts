import { jsonToYDoc, XML_FIELD, yDocToJSON, type DocJSON } from '@wrapt/editor/collab';
import { parseMarkdown, serializeMarkdown } from '@wrapt/editor/markdown';
import { createCollabTestServer, type CollabTestServer } from '@wrapt/editor/testing';
import { ws, type WebSocketHandler } from 'msw';
import { MOCK_USERS } from './fixtures';
import { mockNotes, roleOfNote, type NoteRecord } from './notes';
import { currentMockSession } from './state';

/**
 * The mock collaboration socket (WK2b D2, D15): `ws.link('<origin>/api/v1/collab')` over one
 * `createCollabTestServer` from `@wrapt/editor/testing`, which speaks the same frames as the
 * Rust leader. Every live fixture page is a document seeded from its Markdown
 * (`parseMarkdown`); pages created later are seeded when the Notes mock creates them. The user is
 * the mock session's (no session: close code 4401, which the client treats as "sign in again"),
 * and the role per page is the user's role in its space. Trashing a page ends its sessions with
 * `closed{trashed}`; an `:edit` or an agent revert rewrites the document. The Notes mock reads a
 * page's current Markdown from the document through `mockNotes.liveMarkdown`, so content and
 * export follow what people typed.
 *
 * `ws.link` needs an absolute URL, so it is built from the page's origin.
 */
const origin = typeof location === 'undefined' ? 'http://localhost' : location.origin;
const link = ws.link(`${origin.replace(/^http/, 'ws')}/api/v1/collab`);

let server: CollabTestServer | undefined;
/** How the next test server acknowledges frames; `resetMockCollab` restores the defaults. */
const DEFAULT_OPTIONS = { acks: 'auto', flushMs: 250 } as const;
let options: { acks: 'auto' | 'manual'; flushMs: number } = { ...DEFAULT_OPTIONS };

/** Chooses `manual` acknowledgements (`getCollabServer().ack(...)`) or the flush delay; call before the first connection. */
export function configureMockCollab(next: Partial<typeof options>): void {
  options = { ...options, ...next };
}
/** The Markdown each document was last seeded from (an edit that changes it reseeds). */
const seeded = new Map<string, string>();

const toDoc = (markdown: string): DocJSON => parseMarkdown(markdown);

function roleFor(note: NoteRecord, userId: string) {
  return mockNotes.spaces.has(note.spaceId) ? roleOfNote(note, userId) : null;
}

function applyRoles(collab: CollabTestServer, note: NoteRecord): void {
  for (const { user } of MOCK_USERS) collab.setRole(note.id, user.id, roleFor(note, user.id));
}

function seed(collab: CollabTestServer, note: NoteRecord): void {
  collab.seed(note.id, toDoc(note.markdown));
  seeded.set(note.id, note.markdown);
  applyRoles(collab, note);
}

/** The test server, with every live page of the Notes mock seeded. */
export function getCollabServer(): CollabTestServer {
  if (server === undefined) {
    const collab = createCollabTestServer(options);
    server = collab;
    for (const note of mockNotes.notes.values()) if (note.deletedAt === null) seed(collab, note);
  }
  return server;
}

/** Drops the server and every document; the next connection starts from the fixtures again. */
export function resetMockCollab(): void {
  server?.dispose();
  server = undefined;
  options = { ...DEFAULT_OPTIONS };
  seeded.clear();
}

mockNotes.liveMarkdown = (id) => {
  if (server === undefined || !seeded.has(id)) return undefined;
  return serializeMarkdown(yDocToJSON(server.doc(id)));
};

const subtreeOf = (root: NoteRecord): NoteRecord[] =>
  [...mockNotes.notes.values()].filter((n) => {
    for (let at: NoteRecord | undefined = n, i = 0; at !== undefined && i < 100; i++) {
      if (at.key === root.key) return true;
      at = at.parent === null ? undefined : mockNotes.notes.get(at.parent);
    }
    return false;
  });

/**
 * Adds a sub-page block to the end of a parent's live document (the backend's `notes.child_block`
 * job). It is an insert, not a reseed, so what people typed stays and open editors keep their
 * cursor. The Notes mock has already put the block into the parent's stored Markdown.
 */
function appendChildPage(collab: CollabTestServer, parent: NoteRecord, key: string): void {
  const doc = collab.doc(parent.id);
  const fragment = doc.getXmlFragment(XML_FIELD);
  // A scratch document of the same Yjs build, holding just the block; its node is cloned over.
  const scratch = new (doc.constructor as new () => typeof doc)();
  jsonToYDoc({ type: 'doc', content: [{ type: 'childPage', attrs: { note_id: key } }] }, scratch);
  doc.transact(() => {
    // The scratch fragment holds only element nodes (no hooks), which `insert` accepts.
    const nodes = scratch
      .getXmlFragment(XML_FIELD)
      .toArray()
      .map((node) => node.clone()) as unknown as Parameters<typeof fragment.insert>[1];
    fragment.insert(fragment.length, nodes);
  });
  seeded.set(parent.id, parent.markdown);
}

mockNotes.listeners.add(({ type, note }) => {
  if (server === undefined) return;
  switch (type) {
    case 'created':
      seed(server, note);
      break;
    case 'child_block': {
      const parent = note.parent === null ? undefined : mockNotes.notes.get(note.parent);
      if (parent && seeded.has(parent.id)) appendChildPage(server, parent, note.key);
      break;
    }
    case 'edited':
      // Only a change of the stored Markdown (`:edit`) rewrites the document; a revert or a
      // version bump must not wipe what people typed.
      if (seeded.get(note.id) !== note.markdown) seed(server, note);
      break;
    case 'trashed':
      for (const page of subtreeOf(note)) {
        if (seeded.has(page.id)) server.close(page.id, 'trashed');
      }
      break;
    case 'moved':
    case 'shared':
      for (const page of subtreeOf(note)) if (seeded.has(page.id)) applyRoles(server, page);
      break;
    case 'restored':
    case 'purged':
      break;
  }
});

const bytesOf = async (data: unknown): Promise<Uint8Array | undefined> => {
  if (data instanceof ArrayBuffer) return new Uint8Array(data);
  if (ArrayBuffer.isView(data))
    return new Uint8Array(data.buffer, data.byteOffset, data.byteLength);
  if (typeof Blob !== 'undefined' && data instanceof Blob)
    return new Uint8Array(await data.arrayBuffer());
  return undefined;
};

/**
 * Test-only: a second person on the mock socket. A client that connects with `?as=<user id>` is
 * that user (a known mock user), whoever the session is; module code never sets it.
 */
export const collabUrlAs = (userId: string): string =>
  `/api/v1/collab?as=${encodeURIComponent(userId)}`;

const handler = link.addEventListener('connection', ({ client }) => {
  const as = new URL(client.url).searchParams.get('as');
  const userId =
    as !== null && MOCK_USERS.some((u) => u.user.id === as) ? as : currentMockSession()?.userId;
  if (userId === undefined) {
    client.close(4401, 'unauthenticated');
    return;
  }
  const connection = getCollabServer().accept(userId, {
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
      if (bytes !== undefined) connection.message(bytes);
    });
  });
  client.addEventListener('close', () => {
    connection.closed();
  });
});

/** The mock collaboration socket, for the browser worker and the test servers. */
export const collabHandlers: WebSocketHandler[] = [handler];
