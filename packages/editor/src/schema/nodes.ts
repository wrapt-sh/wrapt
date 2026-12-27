import { mergeAttributes, Node } from '@tiptap/core';
import { isUuid } from './href.ts';

/**
 * Wrapt nodes with plain `parseHTML` and `renderHTML` and no node views, so they serialize to
 * and from HTML. React node views (chips, cards, images) are added on top by the editor
 * component; nothing here imports React.
 */

const str = (element: HTMLElement, name: string): string | null => element.getAttribute(name);
const num = (element: HTMLElement, name: string): number | null => {
  const raw = element.getAttribute(name);
  if (raw === null || raw === '') return null;
  const value = Number(raw);
  return Number.isFinite(value) ? value : null;
};

/** `[[T-205]]`, `[[T-205|label]]`. `ref` is the canonical ref string. */
export const EntityRef = Node.create({
  name: 'entityRef',
  group: 'inline',
  inline: true,
  atom: true,
  selectable: true,
  addAttributes() {
    return {
      ref: { isRequired: true, parseHTML: (el) => str(el, 'data-ref'), rendered: false },
      label: { default: null, parseHTML: (el) => str(el, 'data-label'), rendered: false },
    };
  },
  parseHTML() {
    return [{ tag: 'span[data-type="entity-ref"][data-ref]' }];
  },
  renderHTML({ node }) {
    const ref = String(node.attrs['ref']);
    const label = node.attrs['label'] as string | null;
    const attrs: Record<string, string> = { 'data-type': 'entity-ref', 'data-ref': ref };
    if (label !== null) attrs['data-label'] = label;
    return ['span', attrs, label ?? ref];
  },
  renderText({ node }) {
    const label = node.attrs['label'] as string | null;
    return label ?? String(node.attrs['ref']);
  },
});

/** `@maya`. `handle` is without the `@`; `user_id` is null until the server resolves it. */
export const Mention = Node.create({
  name: 'mention',
  group: 'inline',
  inline: true,
  atom: true,
  selectable: true,
  addAttributes() {
    return {
      user_id: { default: null, parseHTML: (el) => str(el, 'data-user-id'), rendered: false },
      handle: { isRequired: true, parseHTML: (el) => str(el, 'data-handle'), rendered: false },
    };
  },
  parseHTML() {
    return [{ tag: 'span[data-type="mention"][data-handle]' }];
  },
  renderHTML({ node }) {
    const handle = String(node.attrs['handle']);
    const userId = node.attrs['user_id'] as string | null;
    const attrs: Record<string, string> = { 'data-type': 'mention', 'data-handle': handle };
    if (userId !== null) attrs['data-user-id'] = userId;
    return ['span', attrs, `@${handle}`];
  },
  renderText({ node }) {
    return `@${String(node.attrs['handle'])}`;
  },
});

/** A block-level embed of an entity (a `harness-embed` fence in Markdown). */
export const EntityCard = Node.create({
  name: 'entityCard',
  group: 'block',
  atom: true,
  selectable: true,
  draggable: true,
  addAttributes() {
    return {
      ref: { isRequired: true, parseHTML: (el) => str(el, 'data-ref'), rendered: false },
      display: { default: 'card', parseHTML: (el) => str(el, 'data-display'), rendered: false },
    };
  },
  parseHTML() {
    return [{ tag: 'div[data-type="entity-card"][data-ref]' }];
  },
  renderHTML({ node, HTMLAttributes }) {
    return [
      'div',
      mergeAttributes(HTMLAttributes, {
        'data-type': 'entity-card',
        'data-ref': String(node.attrs['ref']),
        'data-display': String(node.attrs['display']),
      }),
      String(node.attrs['ref']),
    ];
  },
});

/** A link to a child page (a `harness-subpage` fence). `note_id` is the page key, `N-12`. */
export const ChildPage = Node.create({
  name: 'childPage',
  group: 'block',
  atom: true,
  selectable: true,
  draggable: true,
  addAttributes() {
    return {
      note_id: { isRequired: true, parseHTML: (el) => str(el, 'data-note-id'), rendered: false },
    };
  },
  parseHTML() {
    return [{ tag: 'div[data-type="child-page"][data-note-id]' }];
  },
  renderHTML({ node, HTMLAttributes }) {
    return [
      'div',
      mergeAttributes(HTMLAttributes, {
        'data-type': 'child-page',
        'data-note-id': String(node.attrs['note_id']),
      }),
      String(node.attrs['note_id']),
    ];
  },
});

/** An uploaded image. No `src`: the host resolves `file_id` to a URL (nothing loads by itself). */
export const WraptImage = Node.create({
  name: 'harnessImage',
  group: 'block',
  atom: true,
  selectable: true,
  draggable: true,
  addAttributes() {
    return {
      file_id: { isRequired: true, parseHTML: (el) => str(el, 'data-file-id'), rendered: false },
      alt: { default: null, parseHTML: (el) => str(el, 'alt'), rendered: false },
      caption: { default: null, parseHTML: (el) => str(el, 'data-caption'), rendered: false },
      width: { default: null, parseHTML: (el) => num(el, 'data-width'), rendered: false },
    };
  },
  parseHTML() {
    return [
      {
        tag: 'img[data-file-id]',
        getAttrs: (el) => (isUuid(el.getAttribute('data-file-id')) ? null : false),
      },
    ];
  },
  renderHTML({ node, HTMLAttributes }) {
    const attrs: Record<string, string | number> = {
      'data-file-id': String(node.attrs['file_id']),
    };
    const alt = node.attrs['alt'] as string | null;
    const caption = node.attrs['caption'] as string | null;
    const width = node.attrs['width'] as number | null;
    if (alt !== null) attrs['alt'] = alt;
    if (caption !== null) attrs['data-caption'] = caption;
    if (width !== null) attrs['data-width'] = width;
    return ['img', mergeAttributes(HTMLAttributes, attrs)];
  },
});

/** An attached file. `name` is the display name, `size` is bytes or null. */
export const WraptFile = Node.create({
  name: 'harnessFile',
  group: 'block',
  atom: true,
  selectable: true,
  draggable: true,
  addAttributes() {
    return {
      file_id: { isRequired: true, parseHTML: (el) => str(el, 'data-file-id'), rendered: false },
      name: { isRequired: true, parseHTML: (el) => str(el, 'data-name'), rendered: false },
      size: { default: null, parseHTML: (el) => num(el, 'data-size'), rendered: false },
    };
  },
  parseHTML() {
    return [
      {
        tag: 'div[data-type="harness-file"][data-file-id]',
        getAttrs: (el) => (isUuid(el.getAttribute('data-file-id')) ? null : false),
      },
    ];
  },
  renderHTML({ node, HTMLAttributes }) {
    const attrs: Record<string, string | number> = {
      'data-type': 'harness-file',
      'data-file-id': String(node.attrs['file_id']),
      'data-name': String(node.attrs['name']),
    };
    const size = node.attrs['size'] as number | null;
    if (size !== null) attrs['data-size'] = size;
    return ['div', mergeAttributes(HTMLAttributes, attrs), String(node.attrs['name'])];
  },
});

export const CALLOUT_VARIANTS = ['info', 'success', 'warning', 'danger'] as const;
export type CalloutVariant = (typeof CALLOUT_VARIANTS)[number];

/** A highlighted block: `> [!NOTE]` info, `[!TIP]` success, `[!WARNING]` warning, `[!CAUTION]` danger. */
export const Callout = Node.create({
  name: 'callout',
  group: 'block',
  content: 'block+',
  defining: true,
  addAttributes() {
    return {
      variant: {
        default: 'info',
        parseHTML: (el) => {
          const value = str(el, 'data-variant');
          return (CALLOUT_VARIANTS as readonly string[]).includes(value ?? '') ? value : 'info';
        },
        rendered: false,
      },
    };
  },
  parseHTML() {
    return [{ tag: 'div[data-type="callout"]' }];
  },
  renderHTML({ node, HTMLAttributes }) {
    return [
      'div',
      mergeAttributes(HTMLAttributes, {
        'data-type': 'callout',
        'data-variant': String(node.attrs['variant']),
      }),
      0,
    ];
  },
});

/**
 * The base-set table (D3, D7): its spec equals TipTap's `Table` node spec, so the schema is the
 * same with or without the `tables` chunk (which swaps in TipTap's Table for prosemirror-tables
 * behaviour). The registry test proves the equality.
 */
export const WraptTable = Node.create({
  name: 'table',
  content: 'tableRow+',
  tableRole: 'table',
  isolating: true,
  group: 'block',
  parseHTML() {
    return [{ tag: 'table' }];
  },
  renderHTML({ HTMLAttributes }) {
    return ['table', HTMLAttributes, ['tbody', 0]];
  },
  // TipTap's Table adds `tableRole` to every node spec through this hook; mirror it so the specs match.
  extendNodeSchema(extension) {
    const role = (extension.config as { tableRole?: unknown }).tableRole;
    return { tableRole: typeof role === 'function' ? (role as () => unknown)() : role };
  },
});
