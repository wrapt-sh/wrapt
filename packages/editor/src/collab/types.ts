import type { Awareness } from 'y-protocols/awareness';
import type * as Y from 'yjs';

/** A user as shown to collaborators. `color` is `#rrggbb` only; without it carets use a theme slot (D15). */
export type CollabUser = { id: string; name: string; color?: string };

export type CollabStatus = 'connecting' | 'connected' | 'offline';

export type CollabState = { status: CollabStatus; synced: boolean };

/**
 * A live connection of one document to the collaboration server (D9). `synced` turns true once the
 * first full sync with the server is applied and never returns to false. The editor stays
 * read-only until then.
 */
export type CollabConnection = {
  readonly status: CollabStatus;
  readonly synced: boolean;
  /** Calls the listener on every change of `status` or `synced`; returns the unsubscribe function. */
  subscribe(listener: (state: CollabState) => void): () => void;
  /** Leaves the room. After it returns nothing is delivered to the document and no listener is called. */
  destroy(): void;
};

export type CollabSession = { docRef: string; doc: Y.Doc; awareness: Awareness };

export type CollabConnector = (session: CollabSession) => CollabConnection;
