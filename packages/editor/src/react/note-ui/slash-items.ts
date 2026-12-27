import { PRESET_HEADING_LEVELS, PRESETS, type WraptPreset } from '../../schema/presets.ts';

/**
 * The slash menu's rows, in the mockup's order (`SLASH` in mockup/app.js). `kind` ids are the
 * mockup's, so `/h1` and `/li` filter the same way. "Advanced" holds the two MVP blocks the
 * mockup has no row for (PRD-02 §6, NTS-FR-10 and -12).
 */
export type SlashKind =
  | 'p'
  | 'h1'
  | 'h2'
  | 'h3'
  | 'quote'
  | 'callout'
  | 'hr'
  | 'li'
  | 'ol'
  | 'todo'
  | 'ref'
  | 'card'
  | 'child'
  | 'code'
  | 'image'
  | 'file'
  | 'toggle'
  | 'table';

export type SlashItem = {
  kind: SlashKind;
  glyph: string;
  label: string;
  /** The Markdown shortcut shown on the right; empty for none. */
  shortcut: string;
};

export type SlashGroup = { group: string; items: SlashItem[] };

export const SLASH_GROUPS: readonly SlashGroup[] = [
  {
    group: 'Basic blocks',
    items: [
      { kind: 'p', glyph: 'T', label: 'Text', shortcut: '' },
      { kind: 'h1', glyph: 'H1', label: 'Heading 1', shortcut: '#' },
      { kind: 'h2', glyph: 'H2', label: 'Heading 2', shortcut: '##' },
      { kind: 'h3', glyph: 'H3', label: 'Heading 3', shortcut: '###' },
      { kind: 'quote', glyph: '❝', label: 'Quote', shortcut: '>' },
      { kind: 'callout', glyph: 'i', label: 'Callout', shortcut: '' },
      { kind: 'hr', glyph: '—', label: 'Divider', shortcut: '---' },
    ],
  },
  {
    group: 'Lists',
    items: [
      { kind: 'li', glyph: '•', label: 'Bulleted list', shortcut: '-' },
      { kind: 'ol', glyph: '1.', label: 'Numbered list', shortcut: '1.' },
      { kind: 'todo', glyph: '☐', label: 'To-do list', shortcut: '[]' },
    ],
  },
  {
    group: 'Wrapt',
    items: [
      { kind: 'ref', glyph: '[[', label: 'Link a task, meeting, test or company', shortcut: '[[' },
      { kind: 'card', glyph: 'AB', label: 'Task, page or test card', shortcut: '' },
      { kind: 'child', glyph: '↳', label: 'Sub-page', shortcut: '' },
    ],
  },
  {
    group: 'Media',
    items: [
      { kind: 'code', glyph: '{}', label: 'Code', shortcut: '```' },
      { kind: 'image', glyph: '▣', label: 'Image', shortcut: '' },
      { kind: 'file', glyph: '⎘', label: 'File', shortcut: '' },
    ],
  },
  {
    group: 'Advanced',
    items: [
      { kind: 'toggle', glyph: '▸', label: 'Toggle list', shortcut: '' },
      { kind: 'table', glyph: '▦', label: 'Table', shortcut: '' },
    ],
  },
];

/** The kinds "turn into" offers: blocks that hold text (the mockup's `TEXT_KINDS`). */
export const TURN_KINDS: ReadonlySet<SlashKind> = new Set<SlashKind>([
  'p',
  'h1',
  'h2',
  'h3',
  'quote',
  'callout',
  'li',
  'ol',
  'todo',
  'code',
]);

/** The node each kind creates; kinds missing here create no block node. */
const KIND_NODES: Partial<Record<SlashKind, string>> = {
  h1: 'heading',
  h2: 'heading',
  h3: 'heading',
  quote: 'blockquote',
  callout: 'callout',
  hr: 'horizontalRule',
  li: 'bulletList',
  ol: 'orderedList',
  todo: 'taskList',
  card: 'entityCard',
  child: 'childPage',
  code: 'codeBlock',
  image: 'harnessImage',
  file: 'harnessFile',
  toggle: 'details',
  table: 'table',
};

/**
 * Whether a preset lets a person create `kind` (PRESETS and PRESET_HEADING_LEVELS). `note` allows
 * every row. `ref` is the `[[` picker, which only `note` has among the presets the slash menu
 * serves.
 */
export function kindAllowedIn(preset: WraptPreset, kind: SlashKind): boolean {
  if (preset === 'note') return true;
  if (kind === 'p') return true;
  if (kind === 'ref') return false;
  const node = KIND_NODES[kind];
  if (node === undefined) return false;
  if (!PRESETS[preset].nodes.includes(node)) return false;
  if (node === 'heading') return PRESET_HEADING_LEVELS[preset].includes(Number(kind.slice(1)));
  return true;
}

export type Availability = {
  /** Whether the preset lets a person create the kind; absent means every kind. */
  allowed?: (kind: SlashKind) => boolean;
  child: boolean;
  upload: boolean;
  /** Whether a block kind can apply where the block sits (a table cell holds only paragraphs). */
  fits?: (kind: SlashKind) => boolean;
};

/** The groups with the rows that match `query` (label contains it, or the kind starts with it). */
export function filterItems(query: string, turn: boolean, available: Availability): SlashGroup[] {
  const q = query.toLowerCase();
  return SLASH_GROUPS.map(({ group, items }) => ({
    group,
    items: items.filter(
      (item) =>
        (!turn || TURN_KINDS.has(item.kind)) &&
        (available.allowed?.(item.kind) ?? true) &&
        !(item.kind === 'child' && !available.child) &&
        (available.fits?.(item.kind) ?? true) &&
        !((item.kind === 'image' || item.kind === 'file') && !available.upload) &&
        (q === '' || item.label.toLowerCase().includes(q) || item.kind.startsWith(q)),
    ),
  })).filter((g) => g.items.length > 0);
}
