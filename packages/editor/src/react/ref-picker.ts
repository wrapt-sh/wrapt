import { Extension } from '@tiptap/core';
import type { Node as PMNode } from '@tiptap/pm/model';
import { Plugin, PluginKey, Selection, type EditorState } from '@tiptap/pm/state';
import type { EditorView } from '@tiptap/pm/view';
import { HANDLE_MAX, isWordChar, matchMention } from '../markdown/mention-grammar.ts';
import { canonicalRef } from '../markdown/reserved.ts';
import type { EditorHostServices, PersonSuggestion, RefSuggestion } from '../types.ts';

/**
 * The suggestion list (WK2b D4): a small ProseMirror plugin, not `@tiptap/suggestion`, with two
 * triggers. `[[query` (`note` and `comment`) asks `services.searchRefs` and inserts a chip; `@query`
 * (every preset whose schema has `mention`) asks `services.searchPeople` and inserts a mention.
 * Both are debounced, abort the previous request on every keystroke, and own the keys while the
 * list is open; only one list is open at a time (the trigger nearest the caret wins). The list
 * itself is `RefPicker.tsx`, which subscribes to the store.
 */

export const DEBOUNCE_MS = 150;
export const MAX_ROWS = 8;
/** The comment composer's number of people rows. */
export const MAX_PEOPLE = 6;
/** A longer query is not a search. */
const MAX_QUERY = 80;

export type PickerStatus = 'idle' | 'loading' | 'ready' | 'error';

/** A row of the list: an entity (`[[`) or a person (`@`). */
export type PickerItem =
  | { type: 'ref'; ref: RefSuggestion }
  | {
      type: 'person';
      person: PersonSuggestion;
      /** The handle without `@`. */
      handle: string;
      /** The handle ends in `.`, `_` or `-`: mention extraction would cut it, so it cannot be chosen. */
      disabled: boolean;
    };

export type PickerState = {
  active: boolean;
  /** Which trigger opened the list. */
  mode: 'ref' | 'person';
  query: string;
  /** The document range of `[[query` or `@query`. */
  range: { from: number; to: number } | null;
  /** Viewport coordinates of the caret (the list opens under it). */
  coords: { left: number; top: number; bottom: number } | null;
  status: PickerStatus;
  items: readonly PickerItem[];
  activeIndex: number;
};

export type RefPickerStore = {
  subscribe: (listener: () => void) => () => void;
  getState: () => PickerState;
  /** The id of the listbox and, with an index, of its option. */
  listboxId: string;
  optionId: (index: number) => string;
  setActive: (index: number) => void;
  /** Inserts the row (a chip, or a mention and a space) in place of the typed trigger and query. */
  select: (index: number) => void;
  /** Closes the list and keeps the text; it opens again at the next `[[`. */
  close: () => void;
  /**
   * Card mode (the slash menu's "Task, page or test card"): the next entity chosen from a `[[`
   * that is alone in its block becomes a block-level card. Cleared when the list closes.
   */
  armCard: () => void;
};

const IDLE: PickerState = {
  active: false,
  mode: 'ref',
  query: '',
  range: null,
  coords: null,
  status: 'idle',
  items: [],
  activeIndex: 0,
};

const pickerKey = new PluginKey('wraptRefPicker');
let counter = 0;

/** `[[query` before the caret, or null. */
export function detectQuery(
  state: EditorState,
): { query: string; from: number; to: number } | null {
  const { selection } = state;
  if (!selection.empty) return null;
  const $from = selection.$from;
  if (!$from.parent.isTextblock || $from.parent.type.spec.code) return null;
  if ($from.marks().some((mark) => mark.type.spec.code)) return null;
  const before = $from.parent.textBetween(0, $from.parentOffset, undefined, '￼');
  const found = /\[\[([^[\]|\n]*)$/.exec(before);
  if (found === null || (found[1] as string).length > MAX_QUERY) return null;
  return { query: found[1] as string, from: $from.pos - found[0].length, to: $from.pos };
}

/**
 * `@query` before the caret, or null: the `@` is not preceded by a word character (the server's
 * boundary, so `a@b` and paths never search) and the query is handle characters only.
 */
export function detectMention(
  state: EditorState,
): { query: string; from: number; to: number } | null {
  const { selection } = state;
  if (!selection.empty) return null;
  const $from = selection.$from;
  if (!$from.parent.isTextblock || $from.parent.type.spec.code) return null;
  if ($from.marks().some((mark) => mark.type.spec.code)) return null;
  const before = $from.parent.textBetween(0, $from.parentOffset, undefined, '￼');
  const found = new RegExp(`@([A-Za-z0-9._-]{0,${String(HANDLE_MAX)}})$`).exec(before);
  if (found === null) return null;
  const head = before.slice(0, found.index);
  const prev = Array.from(head).at(-1) ?? '';
  if (prev !== '' && prev !== '￼' && isWordChar(prev)) return null;
  return { query: found[1] as string, from: $from.pos - found[0].length, to: $from.pos };
}

const bare = (handle: string): string => handle.replace(/^@/, '');

/** The whole handle must survive mention extraction (`@a.` would lose its `.`). */
function mentionable(handle: string): boolean {
  return matchMention(`@${handle}`, 0, '') === handle;
}

export function createRefPicker(options: {
  services: () => EditorHostServices;
  /** The `[[` trigger (`note` and `comment`). */
  refs: boolean;
  /** The `@` trigger (presets whose schema has `mention`). */
  people: boolean;
}): {
  store: RefPickerStore;
  extension: Extension;
} {
  const id = `wrapt-ref-picker-${String(++counter)}`;
  let state: PickerState = IDLE;
  let view: EditorView | undefined;
  let dismissedFrom: number | null = null;
  let timer: ReturnType<typeof setTimeout> | undefined;
  let controller: AbortController | undefined;
  let searched: string | null = null;
  let cardNext = false;
  const listeners = new Set<() => void>();

  /**
   * The combobox attributes go straight onto the editable element: the store changes outside
   * transactions (results arrive later), and ProseMirror only reads `props.attributes` while it
   * updates the document.
   */
  const applyAria = (): void => {
    const dom = view?.dom;
    if (dom === undefined) return;
    const open = state.active;
    // `aria-expanded` is not allowed on a textbox, so while the list is open the editable element
    // is the combobox (a combobox has no `aria-multiline`); closed, it is the textbox again.
    if (open && dom.getAttribute('role') === 'textbox') {
      dom.setAttribute('role', 'combobox');
      dom.removeAttribute('aria-multiline');
    } else if (!open && dom.getAttribute('role') === 'combobox') {
      dom.setAttribute('role', 'textbox');
      dom.setAttribute('aria-multiline', 'true');
    }
    for (const name of [
      'aria-expanded',
      'aria-controls',
      'aria-activedescendant',
      'aria-autocomplete',
      'aria-haspopup',
    ]) {
      dom.removeAttribute(name);
    }
    if (!open) return;
    dom.setAttribute('aria-expanded', 'true');
    dom.setAttribute('aria-controls', id);
    dom.setAttribute('aria-haspopup', 'listbox');
    dom.setAttribute('aria-autocomplete', 'list');
    if (state.items.length > 0) {
      dom.setAttribute('aria-activedescendant', `${id}-option-${String(state.activeIndex)}`);
    }
  };

  const set = (next: PickerState): void => {
    state = next;
    applyAria();
    for (const listener of [...listeners]) listener();
  };

  const stopSearch = (): void => {
    if (timer !== undefined) clearTimeout(timer);
    timer = undefined;
    controller?.abort();
    controller = undefined;
    searched = null;
  };

  const search = (mode: 'ref' | 'person', query: string): void => {
    stopSearch();
    searched = `${mode}:${query}`;
    // A bare `@` lists people (as the comment composer does); a bare `[[` has nothing to search.
    if (mode === 'ref' && query.trim() === '') {
      set({ ...state, status: 'idle', items: [], activeIndex: 0 });
      return;
    }
    set({ ...state, status: 'loading', items: [], activeIndex: 0 });
    timer = setTimeout(() => {
      timer = undefined;
      const mine = new AbortController();
      controller = mine;
      const fail = (): void => {
        if (mine.signal.aborted) return;
        set({ ...state, status: 'error', items: [], activeIndex: 0 });
      };
      if (mode === 'person') {
        options
          .services()
          .searchPeople(query, mine.signal)
          .then((rows) => {
            if (mine.signal.aborted) return;
            const items: PickerItem[] = rows.slice(0, MAX_PEOPLE).map((person) => {
              const handle = bare(person.handle);
              return { type: 'person', person, handle, disabled: !mentionable(handle) };
            });
            set({ ...state, status: 'ready', items, activeIndex: 0 });
          }, fail);
        return;
      }
      options
        .services()
        .searchRefs(query, mine.signal)
        .then((rows) => {
          if (mine.signal.aborted) return;
          // A row the editor cannot turn into a chip (not a valid ref) is dropped.
          const items: PickerItem[] = rows
            .filter((row) => canonicalRef(row.ref) !== null)
            .slice(0, MAX_ROWS)
            .map((ref) => ({ type: 'ref', ref }));
          set({ ...state, status: 'ready', items, activeIndex: 0 });
        }, fail);
    }, DEBOUNCE_MS);
  };

  const update = (editorView: EditorView): void => {
    view = editorView;
    let found: { query: string; from: number; to: number; mode: 'ref' | 'person' } | null = null;
    if (editorView.editable) {
      const ref = options.refs ? detectQuery(editorView.state) : null;
      const person = options.people ? detectMention(editorView.state) : null;
      // The trigger nearest the caret owns the list.
      if (person !== null && (ref === null || person.from > ref.from)) {
        found = { ...person, mode: 'person' };
      } else if (ref !== null) {
        found = { ...ref, mode: 'ref' };
      }
    }
    if (found === null) {
      dismissedFrom = null;
      cardNext = false;
    }
    if (found === null || dismissedFrom === found.from) {
      if (state.active) {
        stopSearch();
        set(IDLE);
      }
      return;
    }
    let coords: PickerState['coords'] = state.coords;
    try {
      const rect = editorView.coordsAtPos(found.to);
      coords = { left: rect.left, top: rect.top, bottom: rect.bottom };
    } catch {
      // no layout (jsdom without stubs): the list opens at the origin
    }
    const range = { from: found.from, to: found.to };
    if (!state.active || state.query !== found.query || state.mode !== found.mode) {
      set({ ...state, active: true, mode: found.mode, query: found.query, range, coords });
      if (searched !== `${found.mode}:${found.query}`) search(found.mode, found.query);
    } else if (
      state.range?.from !== range.from ||
      state.range.to !== range.to ||
      state.coords?.left !== coords?.left ||
      state.coords?.bottom !== coords?.bottom
    ) {
      set({ ...state, range, coords });
    }
  };

  const store: RefPickerStore = {
    listboxId: id,
    optionId: (index) => `${id}-option-${String(index)}`,
    subscribe(listener) {
      listeners.add(listener);
      return () => {
        listeners.delete(listener);
      };
    },
    getState: () => state,
    setActive(index) {
      if (state.items.length === 0) return;
      const count = state.items.length;
      set({ ...state, activeIndex: ((index % count) + count) % count });
    },
    select(index) {
      const item = state.items[index];
      const range = state.range;
      if (item === undefined || range === null || view === undefined) return;
      const { tr } = view.state;
      if (item.type === 'person') {
        const type = view.state.schema.nodes['mention'];
        if (type === undefined || item.disabled) return;
        // The server resolves the handle (user_id stays null, as for a typed mention); the
        // space after it ends the word, so the Markdown is `@handle ` and never `\@handle`.
        tr.replaceWith(range.from, range.to, [
          type.create({ handle: item.handle, user_id: null }),
          view.state.schema.text(' '),
        ]);
      } else {
        const ref = canonicalRef(item.ref.ref);
        const type = view.state.schema.nodes['entityRef'];
        if (ref === null || type === undefined) return;
        const card = view.state.schema.nodes['entityCard'];
        const $from = view.state.doc.resolve(range.from);
        const alone =
          cardNext &&
          card !== undefined &&
          $from.parent.type.name === 'paragraph' &&
          range.from === $from.start() &&
          range.to === $from.end();
        if (alone) {
          // A card is a block: it takes the place of the paragraph that held only `[[query`.
          const start = $from.before();
          const next = $from.after() < view.state.doc.content.size;
          const made = card.create({ ref, display: 'card' });
          const nodes: PMNode[] = [made];
          const paragraph = view.state.schema.nodes['paragraph'];
          if (!next && paragraph !== undefined) nodes.push(paragraph.create());
          tr.replaceWith(start, $from.after(), nodes);
          const after = start + made.nodeSize;
          tr.setSelection(Selection.near(tr.doc.resolve(after), 1));
        } else {
          tr.replaceWith(range.from, range.to, type.create({ ref, label: null }));
        }
        cardNext = false;
      }
      view.dispatch(tr.scrollIntoView());
      view.focus();
    },
    armCard() {
      cardNext = true;
    },
    close() {
      if (!state.active || state.range === null) return;
      dismissedFrom = state.range.from;
      cardNext = false;
      stopSearch();
      set(IDLE);
      view?.focus();
    },
  };

  const plugin = new Plugin({
    key: pickerKey,
    view(editorView) {
      view = editorView;
      update(editorView);
      return {
        update,
        destroy() {
          // Also called when another plugin is registered later (the note gutter and toolbar do
          // that): `update` works the state out again, so the subscribers stay.
          if (view === editorView) view = undefined;
          queueMicrotask(() => {
            if (view === undefined) stopSearch();
          });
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
            if (state.items.length === 0) return false;
            event.preventDefault();
            store.setActive(state.activeIndex + (event.key === 'ArrowDown' ? 1 : -1));
            return true;
          case 'Enter':
          case 'Tab':
            if (state.items.length === 0) return false;
            event.preventDefault();
            // A disabled person row is consumed but not chosen.
            store.select(state.activeIndex);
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

  // Above the keymaps that bind Enter, Tab and the arrows.
  const extension = Extension.create({
    name: 'wraptRefPicker',
    priority: 70000,
    addProseMirrorPlugins() {
      return [plugin];
    },
  });
  return { store, extension };
}
