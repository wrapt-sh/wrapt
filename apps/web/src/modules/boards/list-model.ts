import type {
  BoardFilter,
  BoardFolder,
  BoardRecord,
  BoardSort,
  BoardTemplate,
  TemplatePreview,
} from './types';

/** The filters of the list, in the mockup's order. */
export const FILTERS: readonly { value: BoardFilter; label: string }[] = [
  { value: 'all', label: 'All' },
  { value: 'mine', label: 'Mine' },
  { value: 'starred', label: 'Starred' },
  { value: 'templates', label: 'Templates' },
];

/** The sorts the server offers. */
export const SORTS: readonly { value: BoardSort; label: string }[] = [
  { value: 'opened', label: 'Last opened' },
  { value: 'edited', label: 'Last edited' },
  { value: 'created', label: 'Newest' },
  { value: 'title', label: 'Title' },
];

/** The id of the built-in blank template: the picker's first entry. */
export const BLANK_ID = 'blank';

/** The view-bar line: "6 boards · agents read and write here too". */
export function boardsSubtitle(count: number): string {
  return `${String(count)} ${count === 1 ? 'board' : 'boards'} · agents read and write here too`;
}

/** "All", then the categories of the templates in the order they first appear (Blank has none). */
export function templateCategories(templates: readonly BoardTemplate[]): string[] {
  const seen = new Set<string>();
  for (const t of templates) if (t.id !== BLANK_ID) seen.add(t.category);
  return ['All', ...seen];
}

/**
 * Narrows templates by a search: the query is split on whitespace and every word must occur
 * (case-insensitively) in the title, the description or the category. Templates whose title holds
 * the whole query come first; the order is otherwise kept. An empty query keeps everything.
 */
export function searchTemplates(
  templates: readonly BoardTemplate[],
  search: string,
): BoardTemplate[] {
  const parts = search.toLowerCase().split(/\s+/);
  const words = parts.filter((w) => w !== '');
  if (words.length === 0) return [...templates];
  const matched = templates.filter((t) => {
    const haystack = `${t.title}\n${t.description}\n${t.category}`.toLowerCase();
    return words.every((w) => haystack.includes(w));
  });
  const inTitle = (t: BoardTemplate) => {
    const title = t.title.toLowerCase();
    return words.every((w) => title.includes(w));
  };
  return [...matched.filter(inTitle), ...matched.filter((t) => !inTitle(t))];
}

/** The picker's grid: Blank only under All; a category and the search narrow the rest. */
export function pickerTemplates(
  templates: readonly BoardTemplate[],
  category: string,
  search: string,
): BoardTemplate[] {
  return searchTemplates(
    templates.filter((t) => category === 'All' || (t.id !== BLANK_ID && t.category === category)),
    search,
  );
}

/** The Templates tab of the list: every template but Blank, narrowed by the search. */
export function listedTemplates(
  templates: readonly BoardTemplate[],
  search: string,
): BoardTemplate[] {
  return searchTemplates(
    templates.filter((t) => t.id !== BLANK_ID),
    search,
  );
}

/**
 * What a card's thumbnail draws: the preview of the template the board came from; `null` for an
 * empty board (the thumbnail says "Blank"); `undefined` when there is nothing to draw (the dots).
 */
export function previewFor(
  board: Pick<BoardRecord, 'source' | 'item_count'>,
  templates: readonly BoardTemplate[],
): TemplatePreview | null | undefined {
  if (board.item_count === 0) return null;
  const source = board.source;
  if (source?.kind !== 'template' || source.ref === undefined) return undefined;
  return templates.find((t) => t.id === source.ref)?.preview ?? undefined;
}

/** "Workspace" for a board everyone in the company holds, "Restricted" for the listed people. */
export function accessLabel(board: Pick<BoardRecord, 'visibility'>): 'Workspace' | 'Restricted' {
  return board.visibility === 'restricted' ? 'Restricted' : 'Workspace';
}

/** The longest folder name, in characters (the server's limit). */
export const FOLDER_NAME_MAX = 80;

/** The folder bar's choice: `all` (every board), `none` (boards in no folder) or a folder id. */
export type FolderChoice = string;

export interface FolderChip {
  value: FolderChoice;
  label: string;
  /** The boards shown in it; `null` when the screen does not know it. */
  count: number | null;
  /** Folders carry the "..." menu (rename, delete); All boards and No folder do not. */
  menu: boolean;
}

/**
 * The folder bar (mockup `.bd-fbar`): All boards, one chip per folder (the server lists them by
 * name) with its count, then No folder. The server counts only folders, so the other two counts
 * are `known` from the loaded list, or worked out from each other (All is the folders plus No
 * folder); otherwise they are `null` and the chip shows no number.
 */
export function folderChips(
  folders: readonly BoardFolder[],
  known: { all?: number | undefined; none?: number | undefined },
): FolderChip[] {
  const filed = folders.reduce((sum, f) => sum + f.board_count, 0);
  const all = known.all ?? (known.none === undefined ? null : filed + known.none);
  const none = known.none ?? (known.all === undefined ? null : Math.max(0, known.all - filed));
  return [
    { value: 'all', label: 'All boards', count: all, menu: false },
    ...folders.map((f) => ({ value: f.id, label: f.name, count: f.board_count, menu: true })),
    { value: 'none', label: 'No folder', count: none, menu: false },
  ];
}

/** The `folder` list parameter of a choice: not sent for All boards. */
export function folderParam(choice: FolderChoice): string | undefined {
  return choice === 'all' ? undefined : choice;
}

/** The folder a board is filed in, or `null` (no folder, or one the list does not know). */
export function folderOfBoard(
  board: Pick<BoardRecord, 'folder_id'>,
  folders: readonly BoardFolder[],
): BoardFolder | null {
  const id = board.folder_id ?? null;
  return id === null ? null : (folders.find((f) => f.id === id) ?? null);
}

/**
 * What is wrong with a folder name, in the mockup's words; `null` when it can be sent. `selfId`
 * is the folder being renamed (it may keep its name). Names are unique ignoring case.
 */
export function folderNameProblem(
  name: string,
  folders: readonly BoardFolder[],
  selfId: string | null,
): string | null {
  const trimmed = name.trim();
  if (trimmed === '' || Array.from(trimmed).length > FOLDER_NAME_MAX)
    return 'Use 1 to 80 characters.';
  const lower = trimmed.toLowerCase();
  if (folders.some((f) => f.id !== selfId && f.name.trim().toLowerCase() === lower)) {
    return 'A folder with this name already exists.';
  }
  return null;
}

/** The notice after a folder is deleted: its boards are now in No folder. */
export function folderDeletedText(name: string, boards: number): string {
  const were = boards === 1 ? 'board is' : 'boards are';
  return `Folder ${name} deleted. ${String(boards)} ${were} now in No folder`;
}
