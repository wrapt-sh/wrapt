/** `@wrapt/editor/provider`: the collaboration client of the `note` editor (ADR-0032 client side). */
export { createBackoff, type Backoff, type BackoffOptions } from './backoff.ts';
export { createCollabClient, type CollabClient, type CollabClientOptions } from './client.ts';
export type { Clock, WebSocketConstructor, WebSocketLike } from './link.ts';
export type { Access, WraptYProvider, ProviderState, SaveState } from './provider.ts';
