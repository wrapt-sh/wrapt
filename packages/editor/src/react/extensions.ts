import {
  Extension,
  InputRule,
  type Extensions,
  type KeyboardShortcutCommand,
  type Node as TipTapNode,
} from '@tiptap/core';
import type { Node as PmNode } from '@tiptap/pm/model';
import { Plugin, PluginKey, type Transaction } from '@tiptap/pm/state';
import { ySyncPluginKey } from '@tiptap/y-tiptap';
import { Placeholder } from '@tiptap/extensions';
import {
  wraptExtensions,
  PRESET_HEADING_LEVELS,
  PRESETS,
  type WraptPreset,
} from '../schema/index.ts';
import type { EditorHostServices } from '../types.ts';
import { finalizePendingMention, pendingMentionInput, withChipInputRules } from './input-rules.ts';
import { chipOpening, withNodeViews } from './nodeviews.tsx';

/**
 * The extension set the component runs: the schema's set plus preset gating (D2), the React node
 * views and the editing behaviour (placeholder, submit). The schema stays that of
 * `wraptExtensions`; `nodeviews.test.tsx` proves the dump is identical.
 */

/** Keys that create something: a chord with a modifier. Enter, Tab, Backspace and the like only act inside existing content. */
const CREATION_CHORD = /(^|-)(Mod|Alt|Ctrl|Control|Meta)-/;

/**
 * A preset restricts what a person can create (D2): for every node and mark outside the preset,
 * the input rules go, and so do the creation shortcuts, which are swallowed (a
 * browser would otherwise apply its own formatting to the contenteditable). The extension keeps
 * its schema, parse rules, node view and in-content keys (Enter in a list), so content the preset
 * cannot create still loads, renders and edits.
 */
export function gatePreset(extensions: Extensions, preset: WraptPreset): Extensions {
  const spec = PRESETS[preset];
  const allowed = new Set<string>([...spec.nodes, ...spec.marks]);
  const levels = PRESET_HEADING_LEVELS[preset];
  return extensions.map((extension) => {
    if (extension.type === 'extension') return extension;
    if (!allowed.has(extension.name)) {
      return (extension as TipTapNode).extend({
        addInputRules() {
          return [];
        },
        addKeyboardShortcuts() {
          const own = (this.parent?.() ?? {}) as Record<string, KeyboardShortcutCommand>;
          const kept: Record<string, KeyboardShortcutCommand> = {};
          for (const [key, command] of Object.entries(own)) {
            kept[key] = CREATION_CHORD.test(key) ? () => true : command;
          }
          return kept;
        },
      });
    }
    if (extension.name === 'heading' && levels.length > 0) {
      return extension.configure({ levels: [...levels] });
    }
    return extension;
  });
}

/**
 * `- [ ] ` and `- [x] `: the `- ` has already made a bullet list when `[ ] ` is typed, and the
 * task item's own rule cannot wrap inside a bullet item, so this rule turns that bullet list item
 * into a task. A bare `[ ] ` is the task item's own rule.
 */
const taskFromBullet = Extension.create({
  name: 'wraptTaskFromBullet',
  priority: 1000,
  addInputRules() {
    return [
      new InputRule({
        find: /^\[( |x)?\]\s$/i,
        handler: ({ state, range, match, chain }) => {
          const $from = state.doc.resolve(range.from);
          if (
            $from.depth < 3 ||
            $from.node(-1).type.name !== 'listItem' ||
            $from.node(-2).type.name !== 'bulletList' ||
            $from.index(-1) !== 0
          ) {
            return null;
          }
          const checked = match[1]?.toLowerCase() === 'x';
          chain()
            .deleteRange(range)
            .toggleTaskList()
            .updateAttributes('taskItem', { checked })
            .run();
          return undefined;
        },
      }),
    ];
  },
});

/**
 * A page body holds at most one `childPage` per `note_id`. The slash menu's "Sub-page" inserts its
 * block locally while the server's `notes.child_block` job appends one at the end, in either
 * order, so a transaction that leaves two for one key drops every later one (document order).
 * A read-only editor never writes.
 */
export const oneChildPagePerKey = Extension.create({
  name: 'wraptOneChildPagePerKey',
  addProseMirrorPlugins() {
    const { editor } = this;
    /** The later `childPage` blocks for a key already seen, in document order. */
    const duplicates = (doc: PmNode): { from: number; to: number }[] => {
      const seen = new Set<string>();
      const extra: { from: number; to: number }[] = [];
      doc.descendants((node, pos) => {
        if (node.type.name !== 'childPage') return;
        const key = String(node.attrs['note_id']);
        if (seen.has(key)) extra.push({ from: pos, to: pos + node.nodeSize });
        else seen.add(key);
      });
      return extra;
    };
    const isRemote = (tr: Transaction): boolean =>
      (tr.getMeta(ySyncPluginKey) as { isChangeOrigin?: boolean } | undefined)?.isChangeOrigin ===
      true;
    const removeIn = (tr: Transaction, extra: { from: number; to: number }[]): Transaction => {
      for (const { from, to } of [...extra].reverse()) tr.delete(from, to);
      return tr;
    };
    return [
      new Plugin({
        key: new PluginKey('wraptOneChildPagePerKey'),
        // A local change is cleaned in the same step, so the user's undo covers both. A change
        // that arrived through Yjs is left to the view hook below: y-tiptap holds its binding
        // while it applies a remote change and would not write a delete appended here.
        appendTransaction: (transactions, _old, state) => {
          if (!editor.isEditable || !transactions.some((tr) => tr.docChanged)) return null;
          if (transactions.some(isRemote)) return null;
          const extra = duplicates(state.doc);
          if (extra.length === 0) return null;
          const tr = removeIn(state.tr, extra);
          if (transactions.some((t) => t.getMeta('addToHistory') === false)) {
            tr.setMeta('addToHistory', false);
          }
          return tr;
        },
        view: () => {
          let timer: ReturnType<typeof setTimeout> | undefined;
          let destroyed = false;
          const cleanup = (): void => {
            timer = undefined;
            if (destroyed || editor.isDestroyed || !editor.isEditable) return;
            const extra = duplicates(editor.state.doc);
            if (extra.length === 0) return;
            // A separate local transaction, outside anyone's undo: y-tiptap writes it to the Y.Doc.
            editor.view.dispatch(removeIn(editor.state.tr, extra).setMeta('addToHistory', false));
          };
          return {
            update: (view) => {
              if (timer !== undefined || !editor.isEditable) return;
              if (duplicates(view.state.doc).length > 0) timer = setTimeout(cleanup, 0);
            },
            destroy: () => {
              destroyed = true;
              if (timer !== undefined) clearTimeout(timer);
            },
          };
        },
      }),
    ];
  },
});

export type EditorExtensionOptions = {
  preset: WraptPreset;
  /** `tablesExtensions()`, for `description` and `note`. */
  tables?: Extensions;
  /** `collaborationExtensions(...)`, for `note` with `collab`. */
  collab?: Extensions;
  /** The preset's suggestion picker, plus `createNoteFeatures(...).extensions` for `note`. */
  note?: Extensions;
  /** The placeholder text, read when the placeholder is drawn. */
  placeholder: () => string;
  /** `note` with its chunk: the chunk draws the placeholders, so TipTap's `Placeholder` is dropped. */
  ownPlaceholder?: boolean;
  /** Mod-Enter; returns false when the host has no `onSubmit` (the key then makes a hard break). */
  submit: () => boolean;
  /** Escape after the picker; returns false when the host has no `onEscape`. */
  escape: () => boolean;
  /** Opens a chip's entity or page (`services.openRef`). */
  openRef: EditorHostServices['openRef'];
};

export function editorExtensions(options: EditorExtensionOptions): Extensions {
  const { preset, tables, collab, note = [], placeholder, submit, escape, openRef } = options;
  const base = wraptExtensions(preset, {
    ...(tables === undefined ? {} : { tables }),
    ...(collab === undefined ? {} : { collab }),
  });
  const configured = base
    .filter((extension) => !(options.ownPlaceholder === true && extension.name === 'placeholder'))
    .map((extension) =>
      extension.name === 'placeholder'
        ? Placeholder.configure({
            placeholder,
            showOnlyWhenEditable: false,
          })
        : extension,
    );
  const Submit = Extension.create({
    name: 'wraptSubmit',
    // Below the picker (70000), above the block/list shortcuts (hard break, code block exit).
    priority: 50000,
    addKeyboardShortcuts() {
      return {
        Escape: escape,
        Enter: () => {
          finalizePendingMention(this.editor.view);
          // The usual block/list/code command still owns Enter after finalisation.
          return false;
        },
        'Mod-Enter': () => {
          finalizePendingMention(this.editor.view);
          return submit();
        },
      };
    },
  });
  const tasks = PRESETS[preset].nodes.includes('taskList') ? [taskFromBullet] : [];
  return [
    ...withNodeViews(gatePreset(withChipInputRules(configured), preset)),
    Submit,
    ...(PRESETS[preset].nodes.includes('mention') ? [pendingMentionInput] : []),
    chipOpening(openRef),
    ...(PRESETS[preset].nodes.includes('childPage') ? [oneChildPagePerKey] : []),
    ...tasks,
    ...note,
  ];
}
