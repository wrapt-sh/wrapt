import { Extension, type Editor } from '@tiptap/core';
import { Fragment, type Node as PMNode } from '@tiptap/pm/model';
import { Plugin, PluginKey, Selection, TextSelection, type EditorState } from '@tiptap/pm/state';
import type { EditorView } from '@tiptap/pm/view';
import type { NoteActions } from '../../types.ts';
import type { RefPickerStore } from '../ref-picker.ts';
import {
  filterItems,
  SLASH_GROUPS,
  type SlashGroup,
  type SlashItem,
  type SlashKind,
} from './slash-items.ts';

/**
 * The slash menu (UI5 D4): a small ProseMirror plugin and a store, like the `[[` picker in
 * `react/ref-picker.ts` (not `@tiptap/suggestion`). It opens when a paragraph holds only `/query`
 * (the mockup's rule), from the gutter's "+" on an empty paragraph, and, in "turn into" mode,
 * from the selection toolbar. `SlashMenu.tsx` renders the store.
 */

export type SlashMode = 'insert' | 'turn';

export type SlashState = {
  active: boolean;
  mode: SlashMode;
  query: string;
  groups: SlashGroup[];
  flat: SlashItem[];
  index: number;
  /** Viewport box of the block the menu belongs to; the menu opens under it. */
  coords: { left: number; top: number; bottom: number } | null;
};

export type SlashStore = {
  subscribe: (listener: () => void) => () => void;
  getState: () => SlashState;
  listboxId: string;
  optionId: (index: number) => string;
  setActive: (index: number) => void;
  select: (index: number) => void;
  /** Runs a kind over the block holding the selection; a kind that does not fit there does nothing. */
  run: (kind: SlashKind) => void;
  /** Closes the menu and keeps the text; it opens again at the next `/`. */
  close: () => void;
  /** The gutter's "+": a new empty paragraph below the block at `pos`, with the menu open. */
  openBelow: (pos: number) => void;
  /** The selection toolbar's "Text ›": the menu over the block holding the selection. */
  openTurnInto: () => void;
  /** NoteUI registers how a file is picked for Image and File. */
  setFilePicker: (pick: ((kind: 'image' | 'file') => void) | undefined) => void;
};

const IDLE: SlashState = {
  active: false,
  mode: 'insert',
  query: '',
  groups: [],
  flat: [],
  index: 0,
  coords: null,
};

const slashKey = new PluginKey('wraptSlash');

type AnchorMeta = { add: { id: number; pos: number } } | { remove: number };

/** Positions of pending sub-page cards, by id, mapped through every transaction. */
const anchorKey = new PluginKey<Map<number, number>>('wraptSlashAnchors');
const anchors = new Plugin<Map<number, number>>({
  key: anchorKey,
  state: {
    init: () => new Map(),
    apply(tr, old) {
      const meta = tr.getMeta(anchorKey) as AnchorMeta | undefined;
      if (!tr.docChanged && meta === undefined) return old;
      const next = new Map<number, number>();
      for (const [id, pos] of old) {
        const mapped = tr.mapping.mapResult(pos, -1);
        if (!mapped.deleted) next.set(id, mapped.pos);
      }
      if (meta !== undefined) {
        if ('add' in meta) next.set(meta.add.id, meta.add.pos);
        else next.delete(meta.remove);
      }
      return next;
    },
  },
});
let counter = 0;
const SLASH_TEXT = /^\/(\S*)$/;

type Found = { mode: SlashMode; query: string; from: number; to: number; blockStart: number };

/** The textblock holding the selection, or null. */
function blockOf(state: EditorState): { node: PMNode; start: number; before: number } | null {
  // Select all (and a node selection) sit between blocks: the first text block after counts.
  const $from = state.selection.$from.parent.isTextblock
    ? state.selection.$from
    : Selection.near(state.selection.$from, 1).$from;
  if (!$from.parent.isTextblock) return null;
  return { node: $from.parent, start: $from.start(), before: $from.before() };
}

/** Plain text of a block for the code conversion: chips and mentions as their Markdown text. */
export function plainTextOf(node: PMNode): string {
  let text = '';
  node.forEach((child) => {
    if (child.type.name === 'entityRef') {
      const label = child.attrs['label'] as string | null;
      const ref = String(child.attrs['ref']);
      text += label === null ? `[[${ref}]]` : `[[${ref}|${label}]]`;
    } else if (child.type.name === 'mention') {
      text += `@${String(child.attrs['handle'])}`;
    } else if (child.type.name === 'hardBreak') {
      text += '\n';
    } else {
      text += child.textContent;
    }
  });
  return text;
}

/** Blocks that "turn into" lifts the text out of before it converts it (`clearNodes`). */
const LIFTED = new Set([
  'listItem',
  'taskItem',
  'bulletList',
  'orderedList',
  'taskList',
  'blockquote',
  'callout',
]);

/** The node a kind puts where the block sits; `p` and the inline `[[` kinds need none. */
const KIND_NODE: Partial<Record<SlashKind, string>> = {
  h1: 'heading',
  h2: 'heading',
  h3: 'heading',
  quote: 'blockquote',
  callout: 'callout',
  hr: 'horizontalRule',
  li: 'bulletList',
  ol: 'orderedList',
  todo: 'taskList',
  code: 'codeBlock',
  image: 'harnessImage',
  file: 'harnessFile',
  toggle: 'details',
  table: 'table',
};

/**
 * Whether `kind` can apply to the block holding the selection without the document having to
 * make room: its node must be allowed where the block sits (a table cell holds only
 * paragraphs). Nothing is checked inside lists, quotes and callouts in insert mode, which keeps
 * the behaviour there as it was. The check never changes the document.
 */
export function kindFits(state: EditorState, kind: SlashKind, turn: boolean): boolean {
  const block = blockOf(state);
  if (block === null) return true;
  const $pos = state.doc.resolve(block.start);
  let depth = $pos.depth;
  if (turn) {
    while (depth > 1 && LIFTED.has($pos.node(depth - 1).type.name)) depth -= 1;
  } else if (LIFTED.has($pos.node(depth - 1).type.name)) {
    return true;
  }
  const container = $pos.node(depth - 1);
  const index = $pos.index(depth - 1);
  const inTable = (): boolean => {
    for (let d = depth; d >= 0; d -= 1)
      if ($pos.node(d).type.spec.tableRole === 'table') return true;
    return false;
  };
  if (kind === 'child') return !inTable();
  if (kind === 'p') {
    const paragraph = state.schema.nodes['paragraph'];
    return paragraph === undefined || container.canReplaceWith(index, index + 1, paragraph);
  }
  const name = KIND_NODE[kind];
  if (name === undefined) return true;
  const type = state.schema.nodes[name];
  if (type === undefined) return true;
  if (kind === 'hr') {
    const paragraph = state.schema.nodes['paragraph'];
    return (
      paragraph === undefined ||
      container.canReplace(index, index + 1, Fragment.from([type.create(), paragraph.create()]))
    );
  }
  return container.canReplaceWith(index, index + 1, type);
}

export function createSlashMenu(options: {
  actions: () => NoteActions | undefined;
  canUpload: () => boolean;
  picker: () => RefPickerStore | undefined;
  /** Kinds the preset lets a person create; absent means all (the `note` preset). */
  allowed?: (kind: SlashKind) => boolean;
}): { store: SlashStore; extension: Extension } {
  const id = `wrapt-slash-${String(++counter)}`;
  let state: SlashState = IDLE;
  let view: EditorView | undefined;
  let editor: Editor | undefined;
  let pickFiles: ((kind: 'image' | 'file') => void) | undefined;
  /** Set by the gutter's "+": the empty paragraph (content start) the menu belongs to. */
  let explicitAt: number | null = null;
  /** Set by "Text ›": the block (content start) being turned into something else. */
  let turnAt: number | null = null;
  /** Escape closed the menu for this block (content start); it stays closed until the match ends. */
  let dismissedAt: number | null = null;
  let index = 0;
  const listeners = new Set<() => void>();

  const applyAria = (): void => {
    const dom = view?.dom;
    if (dom === undefined) return;
    if (state.active && dom.getAttribute('role') === 'textbox') {
      dom.setAttribute('role', 'combobox');
      dom.removeAttribute('aria-multiline');
    } else if (!state.active && dom.getAttribute('role') === 'combobox') {
      dom.setAttribute('role', 'textbox');
      dom.setAttribute('aria-multiline', 'true');
    }
    for (const name of [
      'aria-expanded',
      'aria-controls',
      'aria-activedescendant',
      'aria-haspopup',
    ]) {
      dom.removeAttribute(name);
    }
    if (!state.active) return;
    dom.setAttribute('aria-expanded', 'true');
    dom.setAttribute('aria-controls', id);
    dom.setAttribute('aria-haspopup', 'listbox');
    if (state.flat.length > 0) {
      dom.setAttribute('aria-activedescendant', `${id}-option-${String(state.index)}`);
    }
  };

  const set = (next: SlashState): void => {
    state = next;
    applyAria();
    for (const listener of [...listeners]) listener();
  };

  const available = () => ({
    ...(options.allowed === undefined ? {} : { allowed: options.allowed }),
    child: options.actions()?.createChildPage !== undefined,
    upload: options.canUpload(),
  });
  const fitsAt = (editorView: EditorView, turn: boolean) => (kind: SlashKind) =>
    kindFits(editorView.state, kind, turn);

  const detect = (editorView: EditorView): Found | null => {
    if (!editorView.editable) return null;
    const { state: s } = editorView;
    const block = blockOf(s);
    if (block === null) return null;
    if (turnAt !== null) {
      return block.start === turnAt
        ? { mode: 'turn', query: '', from: block.start, to: block.start, blockStart: block.before }
        : null;
    }
    if (block.node.type.name !== 'paragraph' || !s.selection.empty) return null;
    const text = block.node.textContent;
    const match = SLASH_TEXT.exec(text);
    if (match !== null && s.selection.$from.parentOffset === block.node.content.size) {
      return {
        mode: 'insert',
        query: match[1] ?? '',
        from: block.start,
        to: block.start + block.node.content.size,
        blockStart: block.before,
      };
    }
    if (explicitAt === block.start && block.node.content.size === 0) {
      return {
        mode: 'insert',
        query: '',
        from: block.start,
        to: block.start,
        blockStart: block.before,
      };
    }
    return null;
  };

  /** Where the menu opens: under the block it belongs to. */
  const coordsOf = (editorView: EditorView, blockStart: number): SlashState['coords'] => {
    try {
      const dom = editorView.nodeDOM(blockStart);
      if (dom instanceof HTMLElement) {
        const rect = dom.getBoundingClientRect();
        return { left: rect.left, top: rect.top, bottom: rect.bottom };
      }
    } catch {
      // no layout
    }
    return state.coords;
  };

  const update = (editorView: EditorView): void => {
    view = editorView;
    const found = detect(editorView);
    if (found === null) {
      // The match ended; leaving the block also ends a gutter or turn-into session.
      const block = blockOf(editorView.state);
      if (block === null || block.start !== turnAt) turnAt = null;
      if (block === null || block.start !== explicitAt) explicitAt = null;
      dismissedAt = null;
      if (state.active) set(IDLE);
      return;
    }
    if (dismissedAt !== null && dismissedAt === found.from) {
      if (state.active) set(IDLE);
      return;
    }
    const groups = filterItems(found.query, found.mode === 'turn', {
      ...available(),
      fits: fitsAt(editorView, found.mode === 'turn'),
    });
    const flat = groups.flatMap((g) => g.items);
    // The row survives typing (the mockup keeps `sel`); a fresh menu starts on the first row.
    const fresh = !state.active || state.mode !== found.mode;
    index = fresh ? 0 : Math.min(index, Math.max(0, flat.length - 1));
    const coords = coordsOf(editorView, found.blockStart);
    const same =
      state.active &&
      state.mode === found.mode &&
      state.query === found.query &&
      state.index === index &&
      state.coords?.left === coords?.left &&
      state.coords?.bottom === coords?.bottom &&
      state.flat.length === flat.length;
    if (same) return;
    set({ active: true, mode: found.mode, query: found.query, groups, flat, index, coords });
  };

  const run = (item: SlashItem): void => {
    const ed = editor;
    const current = view;
    if (ed === undefined || current === undefined || !current.editable) return;
    const found = detect(current);
    if (found === null) return;
    const kind: SlashKind = item.kind;
    const convert = found.mode === 'turn';
    // Refuse before anything changes: the menu hides these, a direct call must not break the block.
    if (options.allowed?.(kind) === false || !kindFits(current.state, kind, convert)) return;
    explicitAt = null;
    turnAt = null;
    const chain = ed.chain().focus();
    if (!convert) chain.deleteRange({ from: found.from, to: found.to });
    if (convert) {
      // Out of lists, quotes and callouts first; the text and its marks stay.
      chain.clearNodes();
      if (kind === 'code') chain.command(({ tr, state: s }) => toCodeBlock(tr, s));
    }
    switch (kind) {
      case 'p':
        if (!convert) chain.setParagraph();
        break;
      case 'h1':
      case 'h2':
      case 'h3':
        chain.setHeading({ level: Number(kind.slice(1)) as 1 | 2 | 3 });
        break;
      case 'quote':
        chain.setBlockquote();
        break;
      case 'callout':
        chain.wrapIn('callout', { variant: 'info' });
        break;
      case 'li':
        chain.toggleBulletList();
        break;
      case 'ol':
        chain.toggleOrderedList();
        break;
      case 'todo':
        chain.toggleTaskList();
        break;
      case 'code':
        if (!convert) chain.setCodeBlock();
        break;
      case 'hr':
        chain.command(({ tr, state: s }) => {
          const { $from } = tr.selection;
          const rule = s.schema.nodes['horizontalRule'];
          const paragraph = s.schema.nodes['paragraph'];
          if (rule === undefined || paragraph === undefined) return false;
          const start = $from.before();
          tr.replaceWith(start, $from.after(), [rule.create(), paragraph.create()]);
          tr.setSelection(TextSelection.create(tr.doc, start + rule.create().nodeSize + 1));
          return true;
        });
        break;
      case 'toggle':
        chain.setDetails();
        break;
      case 'table':
        chain.insertTable({ rows: 3, cols: 3, withHeaderRow: true });
        break;
      case 'ref':
      case 'card':
        chain.insertContent('[[');
        break;
      case 'child':
      case 'image':
      case 'file':
        break;
    }
    chain.run();
    if (kind === 'card') options.picker()?.armCard();
    if (kind === 'image' || kind === 'file') pickFiles?.(kind);
    if (kind === 'child') void insertChildPage();
  };

  /**
   * Sub-page creation is slow: the place is a tracked position inside the block the command ran
   * in (like a pending upload), mapped through every later transaction, local or remote. The
   * caret may go elsewhere meanwhile. If the block is deleted, the card is dropped.
   */
  let anchorId = 0;
  const insertChildPage = async (): Promise<void> => {
    const actions = options.actions();
    const ed = editor;
    const current = view;
    if (actions?.createChildPage === undefined || ed === undefined || current === undefined) return;
    const id = ++anchorId;
    current.dispatch(
      current.state.tr
        .setMeta(anchorKey, { add: { id, pos: current.state.selection.$from.pos } })
        .setMeta('addToHistory', false),
    );
    const forget = (): void => {
      if (view !== undefined && !view.isDestroyed) {
        view.dispatch(
          view.state.tr.setMeta(anchorKey, { remove: id }).setMeta('addToHistory', false),
        );
      }
    };
    let page: Awaited<ReturnType<NonNullable<NoteActions['createChildPage']>>>;
    try {
      page = await actions.createChildPage();
    } catch {
      forget();
      return;
    }
    const live = view;
    if (live === undefined || live.isDestroyed || ed.isDestroyed) return;
    const at = anchorKey.getState(live.state)?.get(id);
    forget();
    if (page === null || !ed.isEditable || at === undefined) return;
    const { schema, doc } = live.state;
    const type = schema.nodes['childPage'];
    const paragraph = schema.nodes['paragraph'];
    if (type === undefined || paragraph === undefined) return;
    const $at = doc.resolve(Math.min(at, doc.content.size));
    const node = type.create({ note_id: page.key });
    const blank = $at.depth === 1 && $at.parent.type === paragraph && $at.parent.content.size === 0;
    const after = blank ? $at.after() : $at.depth >= 1 ? $at.after(1) : doc.content.size;
    const start = blank ? $at.before() : after;
    const nodes = [node];
    if (after >= doc.content.size) nodes.push(paragraph.create());
    const tr = live.state.tr.replaceWith(start, blank ? after : start, nodes);
    // The caret stays where the user put it, unless it sat in the block that was replaced.
    if (blank && live.state.selection.from >= start && live.state.selection.to <= after) {
      tr.setSelection(TextSelection.near(tr.doc.resolve(start + node.nodeSize), 1));
    }
    live.dispatch(tr);
  };

  const store: SlashStore = {
    listboxId: id,
    optionId: (i) => `${id}-option-${String(i)}`,
    subscribe(listener) {
      listeners.add(listener);
      return () => {
        listeners.delete(listener);
      };
    },
    getState: () => state,
    setActive(i) {
      if (state.flat.length === 0) return;
      const count = state.flat.length;
      index = ((i % count) + count) % count;
      set({ ...state, index });
    },
    select(i) {
      const item = state.flat[i];
      if (item !== undefined) run(item);
    },
    run(kind) {
      const item = SLASH_GROUPS.flatMap((g) => g.items).find((x) => x.kind === kind);
      if (item !== undefined) run(item);
    },
    close() {
      if (!state.active) return;
      const block = view === undefined ? null : blockOf(view.state);
      dismissedAt = block?.start ?? null;
      if (turnAt !== null || explicitAt !== null) {
        turnAt = null;
        explicitAt = null;
      }
      set(IDLE);
      view?.focus();
    },
    openBelow(pos) {
      const ed = editor;
      if (ed === undefined || !ed.isEditable) return;
      const node = ed.state.doc.nodeAt(pos);
      if (node === null) return;
      const at = pos + node.nodeSize;
      const paragraph = ed.schema.nodes['paragraph'];
      if (paragraph === undefined) return;
      explicitAt = at + 1;
      dismissedAt = null;
      ed.chain()
        .focus()
        .command(({ tr }) => {
          tr.insert(at, paragraph.create());
          tr.setSelection(TextSelection.create(tr.doc, at + 1));
          return true;
        })
        .run();
    },
    openTurnInto() {
      const current = view;
      if (current === undefined || !current.editable) return;
      const block = blockOf(current.state);
      if (block === null) return;
      turnAt = block.start;
      dismissedAt = null;
      update(current);
    },
    setFilePicker(pick) {
      pickFiles = pick;
    },
  };

  const plugin = new Plugin({
    key: slashKey,
    view(editorView) {
      view = editorView;
      // ProseMirror recreates every plugin view when a plugin is registered later (the gutter and
      // the selection toolbar do that): the store and its subscribers stay, and the state is
      // worked out again.
      update(editorView);
      return {
        update,
        destroy() {
          if (view === editorView) view = undefined;
        },
      };
    },
    props: {
      handleKeyDown(_view, event) {
        if (!state.active || event.isComposing) return false;
        if (event.ctrlKey || event.metaKey || event.altKey || event.shiftKey) return false;
        switch (event.key) {
          case 'ArrowDown':
          case 'ArrowUp':
            if (state.flat.length === 0) return false;
            event.preventDefault();
            store.setActive(state.index + (event.key === 'ArrowDown' ? 1 : -1));
            return true;
          case 'Enter':
            if (state.flat.length === 0) return false;
            event.preventDefault();
            store.select(state.index);
            return true;
          case 'Escape':
            event.preventDefault();
            store.close();
            return true;
          default:
            return false;
        }
      },
    },
  });

  const extension = Extension.create({
    name: 'wraptSlash',
    // Above the keymaps that bind Enter and the arrows, with the `[[` picker.
    priority: 70000,
    addStorage() {
      return { store };
    },
    addProseMirrorPlugins() {
      editor = this.editor;
      return [plugin, anchors];
    },
  });
  return { store, extension };
}

/** Replaces the textblock holding the selection with a code block of its plain text. */
function toCodeBlock(tr: import('@tiptap/pm/state').Transaction, s: EditorState): boolean {
  const code = s.schema.nodes['codeBlock'];
  if (code === undefined) return false;
  const { $from } = tr.selection;
  if (!$from.parent.isTextblock || $from.parent.type === code) return true;
  const text = plainTextOf($from.parent);
  const start = $from.before();
  tr.replaceWith(
    start,
    $from.after(),
    code.create(null, text === '' ? undefined : s.schema.text(text)),
  );
  tr.setSelection(TextSelection.near(tr.doc.resolve(start + 1)));
  return true;
}
