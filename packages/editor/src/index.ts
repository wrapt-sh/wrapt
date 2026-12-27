/**
 * `@wrapt/editor`: the light entry. Only the lazy component and the public types; TipTap, Yjs
 * and marked load with the implementation chunk (ADR-0027 "Loading"). Wrap `RichTextEditor` in
 * `Suspense`.
 */
import { lazy } from 'react';

export const RichTextEditor = lazy(() => import('./react/RichTextEditorImpl.tsx'));

export { isInsideEditorSurface } from './surface.ts';

export type {
  CollabConnection,
  CollabConnector,
  CollabSession,
  CollabState,
  CollabStatus,
  CollabUser,
  EditorHostServices,
  EditorPreset,
  NoteActions,
  NoteEditorHandle,
  PersonSuggestion,
  RefSuggestion,
  RichTextEditorProps,
  TemplateBlock,
} from './types.ts';
