/** `@wrapt/editor/collab`: the Yjs binding of the `note` editor (ADR-0032 client side). */
export { createCaretProvider, type CaretProvider } from './caret-provider.ts';
export {
  collaborationExtensions,
  syncEditable,
  type CollaborationExtensions,
  type CollaborationOptions,
} from './extensions.ts';
export {
  createContentGuard,
  scanFragment,
  type ContentGuard,
  type ContentGuardListener,
} from './guard.ts';
export { isValidUserColor, userSlot, type Slot } from './slots.ts';
export type {
  CollabConnection,
  CollabConnector,
  CollabSession,
  CollabState,
  CollabStatus,
  CollabUser,
} from './types.ts';
export { jsonToYDoc, XML_FIELD, yDocToJSON, type DocJSON } from './ydoc.ts';
