import { createCollabClient, type CollabClient } from '@wrapt/editor/provider';

/*
 * One collaboration client per tab for boards (ADR-0101 section 3, ADR-0032 client side): every
 * open board shares its socket, which closes 60 s after the last board is left. It is the same
 * client as Notes uses, pointed at the boards socket. The client lives under a registered symbol
 * on the global object, so the tab has one even if this module is evaluated twice (hot reload)
 * and a test can close it between tests without importing module internals.
 */

export const BOARDS_COLLAB_URL = '/api/v1/boards/collab';

const CLIENT = Symbol.for('wrapt.boards.collab-client');
type Holder = { [CLIENT]?: CollabClient };

/** The tab's boards client, created on first use. */
export function boardsCollab(): CollabClient {
  const holder = globalThis as Holder;
  const existing = holder[CLIENT];
  if (existing) return existing;
  const created = createCollabClient({ url: BOARDS_COLLAB_URL });
  holder[CLIENT] = created;
  return created;
}

/** Closes and forgets the tab's client (tests, sign-out). */
export function closeBoardsCollab(): void {
  const holder = globalThis as Holder;
  holder[CLIENT]?.close();
  Reflect.deleteProperty(holder, CLIENT);
}
