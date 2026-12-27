import type { Command, SearchItem } from '../sdk/manifest';
import type { Range } from './match';

export type PaletteItemKind = 'exact' | 'recent' | 'command' | 'entity' | 'nav' | 'ask';

/** One row of the palette. `id` is unique across all groups (the selection is tracked by it). */
export interface PaletteItem {
  id: string;
  kind: PaletteItemKind;
  title: string;
  subtitle?: string;
  /** Highlight ranges in `title`, UTF-16 `[start, end)`. */
  highlights?: readonly Range[];
  /** The entity: opening the row goes to `refUrl(ref)`. */
  ref?: string;
  /** In-app path: opening the row navigates there through the router. */
  href?: `/${string}`;
  /** The command behind a command row. */
  command?: Command;
  /** The project of an entity row (PJ1b): the all-projects scope shows it as a chip. */
  projectId?: string;
  /** The search result behind an entity row, for the manifest's row component. */
  search?: SearchItem;
  /** Resolve state of an exact or recent row (`pending` while the lookup runs). */
  state?: 'pending' | 'active' | 'archived' | 'deleted' | 'merged' | 'restricted' | 'unavailable';
  /** Display only. */
  shortcut?: string;
  /** The question of the "Ask: …" row (HL7): opening the row opens Ask with it. */
  question?: string;
}

export interface PaletteGroup {
  id: string;
  label: string;
  items: readonly PaletteItem[];
}
