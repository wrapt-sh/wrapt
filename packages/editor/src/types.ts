import type { ReactNode } from 'react';
import type { CollabConnector, CollabUser } from './collab/types.ts';

/** The public types of `@wrapt/editor` (ADR-0027 interface block, plan 4.5). Type-only. */
export type {
  CollabConnection,
  CollabConnector,
  CollabSession,
  CollabState,
  CollabStatus,
  CollabUser,
} from './collab/types.ts';

/** What a person can create: see `PRESETS` in `@wrapt/editor/schema`. */
export type EditorPreset = 'comment' | 'description' | 'draft' | 'note';

export type RefSuggestion = { ref: string; title: string; kind: string };
export type PersonSuggestion = { user_id: string; handle: string; name: string };

/** What the host gives the editor: search, rendering of chips, navigation, files. */
export type EditorHostServices = {
  searchRefs(q: string, signal: AbortSignal): Promise<RefSuggestion[]>;
  searchPeople(q: string, signal: AbortSignal): Promise<PersonSuggestion[]>;
  renderChip(ref: string): ReactNode;
  renderEmbed?(ref: string): ReactNode;
  /** Renders a sub-page block (its icon and title). Without it the block shows the key chip. */
  renderChildPage?(key: string): ReactNode;
  openRef(ref: string, mode: 'peek' | 'page'): void;
  uploadFile?(file: File): Promise<{ url: string; name: string }>;
  /** Resolves a file id to a URL. Without a URL the editor shows a placeholder and loads nothing. */
  fileUrl?(fileId: string): string | undefined;
};

/** One block of a page template (the mockup's `NOTE_TEMPLATES` shape). `text` defaults to empty. */
export type TemplateBlock = {
  type: 'p' | 'h1' | 'h2' | 'h3' | 'li' | 'ol' | 'todo' | 'quote' | 'callout' | 'hr';
  text?: string;
};

/** What a host gets from `onReady` (`note` preset only). */
export type NoteEditorHandle = {
  /** One empty paragraph and nothing else. */
  isEmpty(): boolean;
  /**
   * Replaces an empty document with `blocks` in one undoable transaction and puts the caret in
   * the first empty block. Returns `false`, changing nothing, when the editor is destroyed, not
   * synced, not editable or not empty (all re-checked now).
   */
  applyTemplate(blocks: readonly TemplateBlock[]): boolean;
  focus(): void;
};

/** What the `note` preset's selection toolbar and slash menu can ask of the host. A missing action hides its control. */
export type NoteActions = {
  /** "Comment" on a selection, with the selected text. */
  comment?(quote: string): void;
  /** "Turn into task" on a selection, with the selected text. */
  turnIntoTask?(text: string): void;
  /** "Sub-page": creates a child page; `null` means it was not created. */
  createChildPage?(): Promise<{ key: string; title: string } | null>;
};

export type RichTextEditorProps = {
  preset: EditorPreset;
  /** Markdown. Ignored when `collab` is set. */
  value?: string;
  /** `note` preset only. The editor is read-only until the connection is synced. */
  collab?: { docRef: string; connect: CollabConnector; user: CollabUser };
  /** Debounced 150 ms, flushed on blur and unmount, never called under `collab`. */
  onChange?(markdown: string): void;
  /** Mod-Enter. The pending `onChange` is flushed first; this gets the current canonical Markdown. */
  onSubmit?(markdown: string): void;
  /**
   * Escape when no suggestion list consumed it. The picker closes its list first; a later
   * Escape calls the latest callback. The keymap consumes Escape only when this prop is set;
   * without it, the editor's existing Escape behaviour is unchanged.
   */
  onEscape?: () => void;
  /**
   * `'toolbar'` (default): the permanent formatting toolbar. `'floating'`: no permanent toolbar; the
   * selection toolbar and the slash menu appear instead, limited to what the preset lets a person
   * create (`description`: no H1, callouts, cards, toggles or sub-pages). Ignored by `note` and
   * `readOnly`. Hosts that save on blur ask `isInsideEditorSurface` (ADR-0027 amendment).
   */
  chrome?: 'toolbar' | 'floating';
  /**
   * Stamped on every editing-surface attribute this editor draws (also in portals), so the host
   * can ask `isInsideEditorSurface(target, surfaceId)` about this editor alone. Optional.
   */
  surfaceId?: string;
  /** Live counter ("123 / 280", "Over by 12"); typing past the limit is allowed. */
  maxLength?: number;
  placeholder?: string;
  autoFocus?: boolean;
  readOnly?: boolean;
  /** The accessible name of the textbox; falls back to `placeholder`, then the preset's name. */
  ariaLabel?: string;
  /** Content the editor cannot represent without loss: it turns read-only and tells the host. */
  onContentError?(error: Error): void;
  services: EditorHostServices;
  /** `note` preset only: called once when the editor is mounted. */
  onReady?(handle: NoteEditorHandle): void;
  /** `note` preset only: fired on mount and whenever the page becomes empty or stops being empty. */
  onEmptyChange?(empty: boolean): void;
  /** `note` preset only. */
  noteActions?: NoteActions;
};
