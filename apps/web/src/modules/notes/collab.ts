import { createCollabClient, type CollabClient } from '@wrapt/editor/provider';

/*
 * One collaboration client per tab (WK2b D2, D8): every open page shares its socket, which closes
 * 60 s after the last page leaves. The module is loaded with `NoteBody` only; nothing in the route
 * chunk imports it (D14). The client lives under a registered symbol on the global object, so the
 * tab has one even if this module is evaluated twice (hot reload) and a test harness can close it
 * between tests without importing module internals.
 */

export const COLLAB_URL = '/api/v1/collab';

const CLIENT = Symbol.for('wrapt.notes.collab-client');
type Holder = { [CLIENT]?: CollabClient };

/** The tab's client, created on first use. */
export function notesCollab(): CollabClient {
  const holder = globalThis as Holder;
  const existing = holder[CLIENT];
  if (existing) return existing;
  const created = createCollabClient({ url: COLLAB_URL });
  holder[CLIENT] = created;
  return created;
}
