import type { Preview } from '@wrapt/board-engine';
import { createContext, use, useSyncExternalStore } from 'react';
import type {
  BoardUi,
  BoardUiState,
  EmbedDialogState,
  EmbedStatus,
  ItemMenuState,
} from './board-ui';

/** The board's UI model, for the components under the board screen. */
export const BoardUiContext = createContext<BoardUi | null>(null);

export function useBoardUi(): BoardUi {
  const ui = use(BoardUiContext);
  if (ui === null) throw new Error('Board components need a BoardUiContext');
  return ui;
}

/** The board's UI model when there is one (an item view may be shown on its own). */
export function useBoardUiOptional(): BoardUi | null {
  return use(BoardUiContext);
}

/** The tool, the editing item, the minimap switch, the canvas size and read-only. */
export function useBoardUiState(ui: BoardUi): BoardUiState {
  return useSyncExternalStore(ui.state.subscribe, ui.state.get, ui.state.get);
}

/** The gesture preview of the last tool output (ghosts, guides, marquee, handles). */
export function usePreview(ui: BoardUi): Preview | null {
  return useSyncExternalStore(ui.preview.subscribe, ui.preview.get, ui.preview.get);
}

/** The item context menu: where it is and which item it is for, or null when closed. */
export function useItemMenu(ui: BoardUi): ItemMenuState | null {
  return useSyncExternalStore(ui.menu.subscribe, ui.menu.get, ui.menu.get);
}

const noSubscribe = (): (() => void) => () => undefined;

/** Whether this person may edit the board (false in a view rendered without a board). */
export function useBoardWritable(): boolean {
  const ui = useBoardUiOptional();
  return useSyncExternalStore(
    ui?.state.subscribe ?? noSubscribe,
    () => ui !== null && !ui.state.get().readOnly,
    () => false,
  );
}

/** The preview state of one embed card: loading, unavailable after a failure, or undefined. */
export function useEmbedStatus(id: string): EmbedStatus | undefined {
  const ui = useBoardUiOptional();
  return useSyncExternalStore(
    ui?.embedStatus.subscribe ?? noSubscribe,
    () => ui?.embedStatus.get().get(id),
    () => undefined,
  );
}

const NO_TAGS: readonly string[] = [];

/** The tags the board is filtered by (empty: no filter). */
export function useTagFilter(ui: BoardUi | null): readonly string[] {
  return useSyncExternalStore(
    ui?.tagFilter.subscribe ?? noSubscribe,
    () => ui?.tagFilter.get() ?? NO_TAGS,
    () => NO_TAGS,
  );
}

/** The embed link dialog's state: adding a card or editing a link; null when closed. */
export function useEmbedDialog(ui: BoardUi): EmbedDialogState | null {
  return useSyncExternalStore(ui.embedDialog.subscribe, ui.embedDialog.get, ui.embedDialog.get);
}
