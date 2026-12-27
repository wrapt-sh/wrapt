import { Extension } from '@tiptap/core';
import { Plugin, PluginKey } from '@tiptap/pm/state';
import { Decoration, DecorationSet } from '@tiptap/pm/view';

/**
 * The note preset draws its own list markers from a CSS counter (the mockup's look), which starts
 * at 1 whatever the list's `start`. A list that starts elsewhere (`<ol start="3">`, a pasted
 * Markdown list) gets the counter's start here, as a node decoration: the schema is untouched.
 */
export const orderedStart = Extension.create({
  name: 'wraptOrderedStart',
  addProseMirrorPlugins() {
    return [
      new Plugin({
        key: new PluginKey('wraptOrderedStart'),
        props: {
          decorations(state) {
            const found: Decoration[] = [];
            state.doc.descendants((node, pos) => {
              if (node.type.name !== 'orderedList') return;
              const start = Number(node.attrs['start']);
              if (Number.isInteger(start) && start !== 1) {
                found.push(
                  Decoration.node(pos, pos + node.nodeSize, {
                    style: `counter-reset: wrapt-item ${String(start - 1)}`,
                  }),
                );
              }
            });
            return found.length === 0 ? null : DecorationSet.create(state.doc, found);
          },
        },
      }),
    ];
  },
});
