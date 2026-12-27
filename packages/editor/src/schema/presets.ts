/**
 * What a person can *create* per preset (plan 4.2, D2). The schema is the same for every preset:
 * a preset restricts the toolbar, input rules, shortcuts and paste filter, never what loads.
 */
export const PRESET_NAMES = ['comment', 'description', 'draft', 'note'] as const;
export type WraptPreset = (typeof PRESET_NAMES)[number];

export interface PresetSpec {
  readonly nodes: readonly string[];
  readonly marks: readonly string[];
}

const COMMENT_NODES = [
  'doc',
  'text',
  'paragraph',
  'hardBreak',
  'bulletList',
  'orderedList',
  'listItem',
  'codeBlock',
  'entityRef',
  'mention',
] as const;

const ALL_NODES = [
  'doc',
  'text',
  'paragraph',
  'heading',
  'blockquote',
  'bulletList',
  'orderedList',
  'listItem',
  'taskList',
  'taskItem',
  'codeBlock',
  'horizontalRule',
  'hardBreak',
  'table',
  'tableRow',
  'tableHeader',
  'tableCell',
  'details',
  'detailsSummary',
  'detailsContent',
  'callout',
  'entityRef',
  'mention',
  'entityCard',
  'childPage',
  'harnessImage',
  'harnessFile',
] as const;

export const PRESETS: Readonly<Record<WraptPreset, PresetSpec>> = {
  comment: {
    nodes: COMMENT_NODES,
    marks: ['link', 'bold', 'italic', 'strike', 'code'],
  },
  description: {
    nodes: [
      ...COMMENT_NODES,
      'heading',
      'taskList',
      'taskItem',
      'table',
      'tableRow',
      'tableHeader',
      'tableCell',
      'blockquote',
      'horizontalRule',
    ],
    marks: ['link', 'bold', 'italic', 'underline', 'strike', 'highlight', 'code'],
  },
  draft: {
    nodes: ['doc', 'text', 'paragraph', 'hardBreak', 'mention'],
    marks: ['link'],
  },
  note: {
    nodes: ALL_NODES,
    marks: ['link', 'bold', 'italic', 'underline', 'strike', 'highlight', 'code'],
  },
};

/** Heading levels a person can create per preset; `description` allows 2 and 3 only. */
export const PRESET_HEADING_LEVELS: Readonly<Record<WraptPreset, readonly number[]>> = {
  comment: [],
  description: [2, 3],
  draft: [],
  note: [1, 2, 3],
};
