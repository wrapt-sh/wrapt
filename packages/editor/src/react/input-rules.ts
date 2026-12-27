import {
  Extension,
  InputRule,
  type Extensions,
  type InputRuleMatch,
  type Node,
} from '@tiptap/core';
import { Plugin, PluginKey } from '@tiptap/pm/state';
import type { EditorView } from '@tiptap/pm/view';
import { isHandleChar, matchMention } from '../markdown/mention-grammar.ts';
import { matchEntityRef } from '../markdown/tokenizers/inline.ts';

/**
 * Input rules for the two inline nodes Markdown parsing creates: `[[REF]]` and `@handle` (WK2b
 * D4). They recognise exactly what WK0's parser recognises, because they call the parser's own
 * functions (`matchEntityRef` for the chip tokenizer, `matchMention` for the server's handle
 * grammar): typing, pasting and the server's extraction agree. TipTap skips code blocks and code
 * marks itself; `editor.isEditable` guards the read-only editor.
 */

/** TipTap puts this where an atom node stands in the text before the caret. */
const LEAF = '%leaf%';

/** `[[T-205]]` or `[[t-205|label]]` ending exactly at the typed `]`. */
export function findEntityRef(text: string): InputRuleMatch | null {
  if (!text.endsWith(']]')) return null;
  let at = text.lastIndexOf('[[');
  while (at !== -1) {
    if (text[at - 1] !== '\\') {
      const found = matchEntityRef(text.slice(at));
      if (found !== undefined && found.raw.length === text.length - at) {
        return { index: at, text: found.raw, data: { ref: found.ref, label: found.label } };
      }
    }
    at = at === 0 ? -1 : text.lastIndexOf('[[', at - 1);
  }
  return null;
}

/** Characters a handle can never contain: they end it. Newline is not typed text (Enter splits). */
const TERMINATOR = /^[\s,;:!?)\]}"']$/;

/** The mention right before the typed terminator (the longest `matchMention` accepts). */
export function findMention(text: string): InputRuleMatch | null {
  const typed = text.at(-1);
  if (typed === undefined || typed === '\n' || !TERMINATOR.test(typed)) return null;
  const before = text.slice(0, -1);
  let start = before.length;
  while (start > 0 && isHandleChar(before[start - 1] as string)) start--;
  const at = start - 1;
  if (at < 0 || before[at] !== '@') return null;
  const head = before.slice(0, at);
  const prev = head.endsWith(LEAF) ? ']' : (Array.from(head).at(-1) ?? '');
  const handle = matchMention(text, at, prev);
  if (handle === null) return null;
  return { index: at, text: text.slice(at), data: { handle } };
}

const dataOf = (match: unknown): Record<string, string | null> =>
  (match as { data: Record<string, string | null> }).data;

export const entityRefRule = (isEditable: () => boolean): InputRule =>
  new InputRule({
    find: findEntityRef,
    handler: ({ state, range, match }) => {
      const type = state.schema.nodes['entityRef'];
      if (type === undefined || !isEditable()) return null;
      const { ref, label } = dataOf(match);
      state.tr.replaceWith(range.from, range.to, type.create({ ref, label }));
      return undefined;
    },
  });

export const mentionRule = (isEditable: () => boolean): InputRule =>
  new InputRule({
    find: findMention,
    handler: ({ state, range, match }) => {
      const type = state.schema.nodes['mention'];
      if (type === undefined || !isEditable()) return null;
      const handle = String(dataOf(match)['handle']);
      // The typed terminator (and a trailing `.` the grammar leaves out) stay text.
      state.tr.replaceWith(
        range.from,
        range.from + 1 + handle.length,
        type.create({ handle, user_id: null }),
      );
      return undefined;
    },
  });

type InputRange = { from: number; to: number };

/** Session-local input ranges; a `value` replacement resets them in the same transaction. */
export const mentionInputKey = new PluginKey<readonly InputRange[]>('wraptMentionInput');

/** Coalesces adjacent keystrokes, so a whole handle must have come from user input. */
function mergeInputRanges(ranges: InputRange[]): InputRange[] {
  const merged: InputRange[] = [];
  for (const range of ranges.sort((a, b) => a.from - b.from)) {
    const previous = merged.at(-1);
    if (previous !== undefined && range.from <= previous.to) {
      previous.to = Math.max(previous.to, range.to);
    } else {
      merged.push({ ...range });
    }
  }
  return merged;
}

/**
 * Records typed and pasted ranges, never loaded or programmatically inserted text. Runs after
 * input rules: when none handles the input, dispatches ProseMirror's default insertion with an
 * origin marker. Paste already supplies `uiEvent: paste`. Every transaction maps the ranges.
 */
export const pendingMentionInput = Extension.create({
  name: 'wraptPendingMentionInput',
  priority: 50,
  addProseMirrorPlugins() {
    return [
      new Plugin<readonly InputRange[]>({
        key: mentionInputKey,
        state: {
          init: () => [],
          apply(tr, previous) {
            if (tr.getMeta(mentionInputKey) === 'reset') return [];
            const input =
              tr.getMeta(mentionInputKey) === 'input' || tr.getMeta('uiEvent') === 'paste';
            let ranges = [...previous];
            for (const map of tr.mapping.maps) {
              // Exclude replaced text and split at insertions before mapping, so an unmarked
              // edit inside a tracked range cannot acquire a user-input origin.
              map.forEach((from, to) => {
                ranges = ranges.flatMap((range) => {
                  if (to <= range.from || from >= range.to) return [range];
                  return [
                    { from: range.from, to: from },
                    { from: to, to: range.to },
                  ].filter((part) => part.from < part.to);
                });
              });
              ranges = ranges
                .map(({ from, to }) => ({ from: map.map(from, 1), to: map.map(to, -1) }))
                .filter(({ from, to }) => from < to);
              if (input) {
                map.forEach((_oldFrom, _oldTo, from, to) => {
                  if (from < to) ranges.push({ from, to });
                });
              }
              ranges = mergeInputRanges(ranges);
            }
            return ranges;
          },
        },
        props: {
          handleTextInput(view, _from, _to, _text, insert) {
            if (!view.editable) return false;
            view.dispatch(insert().setMeta(mentionInputKey, 'input'));
            return true;
          },
        },
      }),
    ];
  },
});

/** Finalises only the user-entered handle at the caret, using the input rule's own grammar. */
export function finalizePendingMention(view: EditorView): boolean {
  const { state } = view;
  const { selection } = state;
  const $from = selection.$from;
  const type = state.schema.nodes['mention'];
  if (
    !view.editable ||
    view.composing ||
    type === undefined ||
    !selection.empty ||
    !$from.parent.isTextblock ||
    $from.parent.type.spec.code
  ) {
    return false;
  }
  // A one-character leaf placeholder keeps text offsets aligned with document positions.
  const before = $from.parent.textBetween(0, $from.parentOffset, undefined, '\ufffc');
  const match = findMention(`${before} `);
  if (match === null) return false;
  const from = $from.start() + match.index;
  const ranges = mentionInputKey.getState(state) ?? [];
  if (!ranges.some((range) => range.from <= from && range.to >= $from.pos)) return false;
  const code = state.schema.marks['code'];
  if (code !== undefined && state.doc.rangeHasMark(from, $from.pos, code)) return false;
  const handle = String(dataOf(match)['handle']);
  view.dispatch(
    state.tr.replaceWith(from, from + 1 + handle.length, type.create({ handle, user_id: null })),
  );
  return true;
}

/**
 * Adds the rules to the `entityRef` and `mention` nodes. `gatePreset` runs afterwards and removes
 * them from presets that cannot create the node (D2), so gating stays in one place.
 */
export function withChipInputRules(extensions: Extensions): Extensions {
  return extensions.map((extension) => {
    if (extension.type !== 'node') return extension;
    const make =
      extension.name === 'entityRef'
        ? entityRefRule
        : extension.name === 'mention'
          ? mentionRule
          : undefined;
    if (make === undefined) return extension;
    return (extension as Node).extend({
      addInputRules() {
        return [make(() => this.editor.isEditable)];
      },
    });
  });
}
