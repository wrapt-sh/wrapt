import {
  Fragment,
  Slice,
  type Mark,
  type Node as PMNode,
  type NodeType,
  type Schema,
} from '@tiptap/pm/model';
import type { EditorView } from '@tiptap/pm/view';
import { canonicalizeDoc } from '../markdown/index.ts';
import { HANDLE_PATTERN } from '../markdown/mention-grammar.ts';
import { canonicalRef, pageKey } from '../markdown/reserved.ts';
import {
  isAllowedHref,
  isUuid,
  PRESET_HEADING_LEVELS,
  PRESETS,
  type WraptPreset,
} from '../schema/index.ts';

/**
 * Paste sanitization (plan 4.6). ProseMirror parses pasted HTML through the schema in an inert
 * document, so only what the schema knows can become content. Two hooks add to that:
 *
 * - `transformPastedHTML` works on an inert DOM before parsing: it removes active content and
 *   attributes, applies the link and image policy, validates Wrapt elements, maps headings and
 *   flattens table cells (a cell holds exactly one paragraph, D3).
 * - `transformPasted` works on the parsed slice: it converts what the preset cannot create (D2) and
 *   normalises tables as `canonicalizeDoc` does.
 *
 * Plain-text paste is left to ProseMirror: it stays text.
 */

// ---------------------------------------------------------------- HTML

/** Removed with their content: nothing in them is ever document content. */
const REMOVED = 'script, style, template, iframe, object, embed, svg, math';

const BLOCK_TAGS = new Set([
  'P',
  'DIV',
  'H1',
  'H2',
  'H3',
  'H4',
  'H5',
  'H6',
  'UL',
  'OL',
  'LI',
  'BLOCKQUOTE',
  'PRE',
  'TABLE',
  'HR',
  'DETAILS',
  'SECTION',
  'ARTICLE',
  'HEADER',
  'FOOTER',
  'ASIDE',
  'FIGURE',
  'FIGCAPTION',
  'DL',
  'DT',
  'DD',
  'FORM',
  'MAIN',
  'NAV',
  'ADDRESS',
  'FIELDSET',
  'SUMMARY',
  'TBODY',
  'THEAD',
  'TFOOT',
  'TR',
]);

const TEXT_NODE = 3;
const ELEMENT_NODE = 1;

const hasText = (nodes: Node[]): boolean => nodes.some((n) => (n.textContent ?? '').trim() !== '');

/** The lines of a table cell: inline runs, one per block, list item or `<br>`. */
function cellLines(cell: Element, doc: Document): Node[][] {
  const lines: Node[][] = [];
  let line: Node[] = [];
  const endLine = (): void => {
    if (hasText(line)) lines.push(line);
    line = [];
  };
  const walk = (parent: Node): void => {
    for (const child of Array.from(parent.childNodes)) {
      if (child.nodeType === TEXT_NODE) {
        line.push(child);
      } else if (child.nodeType === ELEMENT_NODE) {
        const element = child as Element;
        const tag = element.tagName;
        if (tag === 'TABLE') {
          endLine();
          const text = Array.from(element.querySelectorAll('td, th'))
            .map((c) => c.textContent.replace(/\s+/g, ' ').trim())
            .filter((t) => t !== '')
            .join(' · ');
          if (text !== '') lines.push([doc.createTextNode(text)]);
        } else if (tag === 'PRE') {
          endLine();
          for (const text of element.textContent.split('\n')) {
            if (text.trim() !== '') lines.push([doc.createTextNode(text)]);
          }
        } else if (tag === 'HR' || tag === 'BR') {
          endLine();
        } else if (BLOCK_TAGS.has(tag)) {
          endLine();
          walk(element);
          endLine();
        } else {
          line.push(element);
        }
      }
    }
  };
  walk(cell);
  endLine();
  return lines;
}

/** Every `td` and `th` becomes one `<p>`; its blocks follow each other separated by `<br>`. */
function flattenCells(doc: Document): void {
  for (const cell of Array.from(doc.querySelectorAll('td, th'))) {
    const lines = cellLines(cell, doc);
    const paragraph = doc.createElement('p');
    lines.forEach((line, index) => {
      if (index > 0) paragraph.append(doc.createElement('br'));
      paragraph.append(...line);
    });
    cell.replaceChildren(paragraph);
    // `colspan` and `rowspan` stay: `canonicalizeDoc` needs them to place every cell on the grid
    // before it splits the spans, so each value keeps its column.
  }
}

function replaceWithText(element: Element, text: string, doc: Document, block: boolean): void {
  if (block) {
    const paragraph = doc.createElement('p');
    paragraph.textContent = text;
    element.replaceWith(paragraph);
  } else {
    element.replaceWith(doc.createTextNode(text));
  }
}

function sanitizeDocument(doc: Document, preset: WraptPreset): void {
  for (const element of Array.from(doc.querySelectorAll(REMOVED))) element.remove();

  for (const element of Array.from(doc.body.querySelectorAll('*'))) {
    for (const name of element.getAttributeNames()) {
      if (name.startsWith('on') || name === 'style' || name === 'data-id') {
        element.removeAttribute(name);
      }
    }
  }

  // Links: a destination the policy rejects loses the link and keeps the text.
  for (const anchor of Array.from(doc.querySelectorAll('a'))) {
    if (!isAllowedHref(anchor.getAttribute('href')))
      anchor.replaceWith(...Array.from(anchor.childNodes));
  }

  // Images are content only when they are Wrapt files; an external image is never requested.
  for (const image of Array.from(doc.querySelectorAll('img'))) {
    if (isUuid(image.getAttribute('data-file-id'))) {
      image.removeAttribute('src');
      image.removeAttribute('srcset');
    } else {
      image.remove();
    }
  }

  for (const mention of Array.from(doc.querySelectorAll('[data-type="mention"]'))) {
    const handle = mention.getAttribute('data-handle') ?? '';
    if (HANDLE_PATTERN.test(handle)) mention.removeAttribute('data-user-id');
    else replaceWithText(mention, mention.textContent, doc, false);
  }
  for (const chip of Array.from(doc.querySelectorAll('[data-type="entity-ref"]'))) {
    const ref = canonicalRef(chip.getAttribute('data-ref') ?? '');
    if (ref === null) replaceWithText(chip, chip.textContent, doc, false);
    else chip.setAttribute('data-ref', ref);
  }
  for (const card of Array.from(doc.querySelectorAll('[data-type="entity-card"]'))) {
    const ref = canonicalRef(card.getAttribute('data-ref') ?? '');
    if (ref === null) replaceWithText(card, card.getAttribute('data-ref') ?? '', doc, true);
    else card.setAttribute('data-ref', ref);
  }
  for (const page of Array.from(doc.querySelectorAll('[data-type="child-page"]'))) {
    const key = pageKey(page.getAttribute('data-note-id') ?? '');
    if (key === null) replaceWithText(page, page.getAttribute('data-note-id') ?? '', doc, true);
    else page.setAttribute('data-note-id', key);
  }

  // Headings: levels the schema has (1 to 3), and for `description` from 2.
  const levels = PRESET_HEADING_LEVELS[preset];
  const lowest = levels.length > 0 ? Math.min(...levels) : 1;
  for (const heading of Array.from(doc.querySelectorAll('h1, h2, h3, h4, h5, h6'))) {
    const level = Number(heading.tagName.slice(1));
    const target = Math.min(3, Math.max(lowest, level));
    if (target === level) continue;
    const replacement = doc.createElement(`h${String(target)}`);
    replacement.append(...Array.from(heading.childNodes));
    heading.replaceWith(replacement);
  }

  flattenCells(doc);
}

// ---------------------------------------------------------------- slice

type Context = {
  schema: Schema;
  nodes: ReadonlySet<string>;
  marks: ReadonlySet<string>;
  levels: readonly number[];
};

function nodeType(schema: Schema, name: string): NodeType {
  const type = schema.nodes[name];
  if (type === undefined) throw new Error(`the schema has no ${name} node`);
  return type;
}

/** Creates `type` around `content`, repairing the content when the type would reject it. */
function make(type: NodeType, attrs: PMNode['attrs'] | null, content: PMNode[]): PMNode[] {
  let fragment = Fragment.from(content);
  if (!type.validContent(fragment)) {
    const fill = type.contentMatch.fillBefore(fragment, true);
    if (fill === null) return content.length === 0 ? [] : content;
    fragment = fill.append(fragment);
    if (!type.validContent(fragment)) return content;
  }
  return [type.create(attrs, fragment)];
}

const keepMarks = (marks: readonly Mark[], ctx: Context): Mark[] =>
  marks.filter((m) => ctx.marks.has(m.type.name));

function textOf(ctx: Context, text: string, marks: readonly Mark[]): PMNode[] {
  return text === '' ? [] : [ctx.schema.text(text, keepMarks(marks, ctx))];
}

function convertInline(fragment: Fragment, ctx: Context): PMNode[] {
  const out: PMNode[] = [];
  fragment.forEach((node) => {
    const name = node.type.name;
    if (node.isText) {
      out.push(...textOf(ctx, node.text ?? '', node.marks));
    } else if (name === 'hardBreak') {
      out.push(node);
    } else if (name === 'mention') {
      if (ctx.nodes.has('mention')) out.push(node.mark(keepMarks(node.marks, ctx)));
      else out.push(...textOf(ctx, `@${String(node.attrs['handle'])}`, node.marks));
    } else if (name === 'entityRef') {
      if (ctx.nodes.has('entityRef')) out.push(node.mark(keepMarks(node.marks, ctx)));
      else {
        const label = node.attrs['label'] as string | null;
        out.push(...textOf(ctx, label ?? String(node.attrs['ref']), node.marks));
      }
    } else {
      out.push(...textOf(ctx, node.textContent, node.marks));
    }
  });
  return out;
}

const paragraphOf = (ctx: Context, inline: PMNode[]): PMNode[] =>
  inline.length === 0 ? [] : [nodeType(ctx.schema, 'paragraph').create(null, inline)];

/** A chip for a ref in a paragraph, or its text where the preset has no chips. */
function chipParagraph(ctx: Context, ref: string): PMNode[] {
  const chip = ctx.schema.nodes['entityRef'];
  return paragraphOf(
    ctx,
    ctx.nodes.has('entityRef') && chip !== undefined
      ? [chip.create({ ref })]
      : textOf(ctx, ref, []),
  );
}

/** The inline content of a table row: cells in order, separated by " · ". */
function rowParagraph(row: PMNode, ctx: Context): PMNode[] {
  const parts: PMNode[] = [];
  row.forEach((cell) => {
    const inline: PMNode[] = [];
    cell.forEach((child) => {
      if (inline.length > 0) inline.push(...textOf(ctx, ' ', []));
      inline.push(...convertInline(child.content, ctx));
    });
    if (parts.length > 0) parts.push(...textOf(ctx, ' · ', []));
    parts.push(...inline);
  });
  return paragraphOf(ctx, parts);
}

function convertBlocks(fragment: Fragment, ctx: Context): PMNode[] {
  const out: PMNode[] = [];
  fragment.forEach((node) => {
    out.push(...convertBlock(node, ctx));
  });
  return out;
}

function normalizeTable(table: PMNode, ctx: Context): PMNode[] {
  const canonical = canonicalizeDoc({ type: 'doc', content: [table.toJSON() as never] });
  const json = canonical.content?.[0];
  if (json === undefined) return [];
  return [ctx.schema.nodeFromJSON(json)];
}

function convertBlock(node: PMNode, ctx: Context): PMNode[] {
  const name = node.type.name;
  const allowed = ctx.nodes.has(name);
  const { schema } = ctx;
  const type = node.type;

  switch (name) {
    case 'paragraph':
      return make(type, node.attrs, convertInline(node.content, ctx));
    case 'heading': {
      if (!allowed) return paragraphOf(ctx, convertInline(node.content, ctx));
      const level = Number(node.attrs['level']);
      const target = ctx.levels.includes(level)
        ? level
        : Math.min(Math.max(level, Math.min(...ctx.levels)), Math.max(...ctx.levels));
      return make(type, { ...node.attrs, level: target }, convertInline(node.content, ctx));
    }
    case 'codeBlock': {
      if (allowed) return [node];
      const lines = node.textContent.split('\n');
      const inline: PMNode[] = [];
      lines.forEach((line, index) => {
        if (index > 0) inline.push(nodeType(schema, 'hardBreak').create());
        inline.push(...textOf(ctx, line, []));
      });
      return paragraphOf(ctx, inline);
    }
    case 'horizontalRule':
      return allowed ? [node] : [];
    case 'bulletList':
    case 'orderedList':
    case 'taskList': {
      if (allowed) {
        const items = Array.from({ length: node.childCount }, (_, i) => node.child(i)).flatMap(
          (item) => make(item.type, item.attrs, convertBlocks(item.content, ctx)),
        );
        return make(type, node.attrs, items);
      }
      if (name === 'taskList' && ctx.nodes.has('bulletList')) {
        const listItem = nodeType(schema, 'listItem');
        const items = Array.from({ length: node.childCount }, (_, i) => node.child(i)).flatMap(
          (item) => make(listItem, null, convertBlocks(item.content, ctx)),
        );
        return make(nodeType(schema, 'bulletList'), null, items);
      }
      return convertBlocks(node.content, ctx);
    }
    case 'listItem':
    case 'taskItem':
    case 'tableCell':
    case 'tableHeader':
      return convertBlocks(node.content, ctx);
    case 'detailsContent':
      // the required wrapper of a toggle's body: kept wherever toggles can exist
      return allowed && ctx.nodes.has('details')
        ? make(type, node.attrs, convertBlocks(node.content, ctx))
        : convertBlocks(node.content, ctx);
    case 'blockquote':
    case 'callout':
      return allowed
        ? make(type, node.attrs, convertBlocks(node.content, ctx))
        : convertBlocks(node.content, ctx);
    case 'details': {
      if (allowed) return make(type, node.attrs, convertBlocks(node.content, ctx));
      // a toggle: the summary line, then the body
      const out: PMNode[] = [];
      node.forEach((part) => {
        out.push(
          ...(part.type.name === 'detailsSummary'
            ? paragraphOf(ctx, convertInline(part.content, ctx))
            : convertBlocks(part.content, ctx)),
        );
      });
      return out;
    }
    case 'detailsSummary':
      return allowed
        ? make(type, node.attrs, convertInline(node.content, ctx))
        : paragraphOf(ctx, convertInline(node.content, ctx));
    case 'table': {
      if (allowed) return normalizeTable(node, ctx);
      const rows: PMNode[] = [];
      node.forEach((row) => {
        rows.push(...rowParagraph(row, ctx));
      });
      return rows;
    }
    case 'tableRow':
      return rowParagraph(node, ctx);
    case 'entityCard':
      return allowed ? [node] : chipParagraph(ctx, String(node.attrs['ref']));
    case 'childPage':
      return allowed ? [node] : chipParagraph(ctx, String(node.attrs['note_id']));
    case 'harnessImage':
      return allowed ? [node] : paragraphOf(ctx, textOf(ctx, String(node.attrs['alt'] ?? ''), []));
    case 'harnessFile':
      return allowed ? [node] : paragraphOf(ctx, textOf(ctx, String(node.attrs['name'] ?? ''), []));
    default:
      if (node.inlineContent) return paragraphOf(ctx, convertInline(node.content, ctx));
      return convertBlocks(node.content, ctx);
  }
}

function convertTop(fragment: Fragment, ctx: Context): Fragment {
  const out: PMNode[] = [];
  fragment.forEach((node) => {
    if (node.isInline) out.push(...convertInline(Fragment.from(node), ctx));
    else out.push(...convertBlock(node, ctx));
  });
  return Fragment.from(out);
}

/** Converts a pasted slice to what `preset` can create; the slice is returned as is when nothing changes. */
export function filterSlice(slice: Slice, preset: WraptPreset, schema: Schema): Slice {
  const spec = PRESETS[preset];
  const ctx: Context = {
    schema,
    nodes: new Set(spec.nodes),
    marks: new Set(spec.marks),
    levels: PRESET_HEADING_LEVELS[preset].length > 0 ? PRESET_HEADING_LEVELS[preset] : [1, 2, 3],
  };
  const content = convertTop(slice.content, ctx);
  if (content.eq(slice.content)) return slice;
  const open = Slice.maxOpen(content);
  return new Slice(
    content,
    Math.min(slice.openStart, open.openStart),
    Math.min(slice.openEnd, open.openEnd),
  );
}

// ---------------------------------------------------------------- hooks

export type PasteHandlers = {
  transformPastedHTML: (html: string) => string;
  transformPasted: (slice: Slice, view: EditorView) => Slice;
};

export function createPasteHandlers(preset: WraptPreset): PasteHandlers {
  return {
    transformPastedHTML(html) {
      const doc = new DOMParser().parseFromString(html, 'text/html');
      sanitizeDocument(doc, preset);
      return doc.body.innerHTML;
    },
    transformPasted(slice, view) {
      return filterSlice(slice, preset, view.state.schema);
    },
  };
}
