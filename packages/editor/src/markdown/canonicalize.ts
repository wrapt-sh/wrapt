import { isAllowedHref, isUuid } from '../schema/href.ts';
import { HANDLE_PATTERN, matchMention } from './mention-grammar.ts';
import { canonicalRef, pageKey, reservedFenceNode } from './reserved.ts';
import { CALLOUT_VARIANTS, markRank, str, type DocMark, type DocNode } from './types.ts';

/**
 * `canonicalizeDoc` (plan D14, 4.3): maps any valid document into the canonical domain, the set of
 * documents Markdown can express exactly. Idempotent. The serializer applies it first, and the
 * parser applies it last, so `parse(serialize(doc)) = canonicalizeDoc(doc)` for every valid doc.
 *
 * Attributes that equal their default are omitted, so the canonical JSON of a document is unique.
 * Block ids and the other attributes Markdown does not carry (`harnessImage.width`,
 * `harnessFile.size`, `colwidth`) are kept untouched; tests compare modulo those.
 */

const TEXT_LIST = new Set(['bulletList', 'orderedList', 'taskList']);
const MAX_LABEL = 200;

const emptyParagraph = (): DocNode => ({ type: 'paragraph' });

/** Drops attributes that equal the default (or null) and the `attrs` object when nothing is left. */
function withAttrs(node: DocNode, attrs: Record<string, unknown>): DocNode {
  const kept: Record<string, unknown> = {};
  for (const [key, value] of Object.entries(attrs)) {
    if (value !== undefined && value !== null) kept[key] = value;
  }
  const rest = { ...node };
  delete rest.attrs;
  return Object.keys(kept).length > 0 ? { ...rest, attrs: kept } : rest;
}

const attrOf = (node: DocNode, key: string): unknown => node.attrs?.[key];

/** A single line of text: line breaks become one space, the edges are trimmed. */
const oneLine = (value: unknown): string | null => {
  if (typeof value !== 'string') return null;
  const line = value.replace(/\s*[\r\n]+\s*/g, ' ').trim();
  return line === '' ? null : line;
};

// ---------------------------------------------------------------- marks

function normalizeMarks(
  marks: DocMark[] | undefined,
  allowCode: boolean,
  allowLink = true,
): DocMark[] {
  const byType = new Map<string, DocMark>();
  for (const mark of marks ?? []) {
    if (markRank(mark.type) >= 7) continue; // not a schema mark
    if (mark.type === 'code' && !allowCode) continue;
    if (mark.type === 'link' && !allowLink) continue;
    if (mark.type === 'link') {
      const href = mark.attrs?.['href'];
      if (!isAllowedHref(href)) continue; // step 7
      byType.set('link', { type: 'link', attrs: { href } });
    } else {
      byType.set(mark.type, { type: mark.type });
    }
  }
  return [...byType.values()].sort((a, b) => markRank(a.type) - markRank(b.type));
}

const markKey = (mark: DocMark): string =>
  mark.type === 'link' ? `link:${String(mark.attrs?.['href'])}` : mark.type;
const marksKey = (marks: DocMark[] | undefined): string => (marks ?? []).map(markKey).join('|');
const hasCode = (node: DocNode): boolean => node.marks?.some((m) => m.type === 'code') === true;

const withMarks = (node: DocNode, marks: DocMark[]): DocNode => {
  const rest = { ...node };
  delete rest.marks;
  return marks.length > 0 ? { ...rest, marks } : rest;
};

// ---------------------------------------------------------------- inline content

const isText = (n: DocNode | undefined): n is DocNode & { text: string } =>
  n?.type === 'text' && typeof n.text === 'string';

function mergeText(nodes: DocNode[]): DocNode[] {
  const out: DocNode[] = [];
  for (const node of nodes) {
    if (isText(node) && node.text === '') continue;
    const last = out.at(-1);
    if (isText(node) && isText(last) && marksKey(node.marks) === marksKey(last.marks)) {
      out[out.length - 1] = { ...last, text: last.text + node.text };
    } else {
      out.push(node);
    }
  }
  return out;
}

function labelOf(value: unknown): string | null {
  if (typeof value !== 'string') return null;
  const label = value.trim();
  if (label === '' || Array.from(label).length > MAX_LABEL) return null;
  if (label.includes(']]') || label.endsWith(']') || /[\r\n]/.test(label)) return null;
  return label;
}

/** Step 1 of inline canonicalization: expand line breaks, validate marks and atoms. */
/**
 * In a table cell every `|` is written `\|`, and the table splitter reads a pipe after an odd run
 * of backslashes as escaped. A backslash run before a pipe in code or a chip label therefore cannot
 * be written inside a cell; the code mark and the label are dropped rather than the text.
 */
const ODD_BACKSLASH_PIPE = /(?:^|[^\\])(?:\\\\)*\\\|/;

function expandInline(content: DocNode[] | undefined, inCell: boolean): DocNode[] {
  const out: DocNode[] = [];
  for (const node of content ?? []) {
    if (node.type === 'text') {
      let marks = normalizeMarks(node.marks, true);
      const raw = node.text ?? '';
      if (inCell && ODD_BACKSLASH_PIPE.test(raw)) marks = marks.filter((m) => m.type !== 'code');
      if (marks.some((m) => m.type === 'code')) {
        out.push(withMarks({ type: 'text', text: raw.replace(/\r\n|\r|\n/g, ' ') }, marks));
      } else {
        // outside code a tab is a space (marked expands tabs inside lists and quotes)
        raw
          .replace(/\t/g, ' ')
          .split(/\r\n|\r|\n/)
          .forEach((part, i) => {
            if (i > 0) out.push({ type: 'hardBreak' });
            out.push(withMarks({ type: 'text', text: part }, marks));
          });
      }
    } else if (node.type === 'hardBreak') {
      out.push({ type: 'hardBreak' });
    } else if (node.type === 'entityRef') {
      // a chip is its own link; a link around `[[…]]` is beyond marked's bracket nesting
      const ref =
        typeof attrOf(node, 'ref') === 'string'
          ? canonicalRef(attrOf(node, 'ref') as string)
          : null;
      const marks = normalizeMarks(node.marks, false, false);
      if (ref === null) {
        out.push(
          withMarks(
            { type: 'text', text: str(attrOf(node, 'label') ?? attrOf(node, 'ref')) },
            marks,
          ),
        );
      } else {
        let label = labelOf(attrOf(node, 'label'));
        if (inCell && label !== null && ODD_BACKSLASH_PIPE.test(label)) label = null;
        out.push(withMarks(withAttrs({ type: 'entityRef' }, { ref, label }), marks));
      }
    } else if (node.type === 'mention') {
      const handle = attrOf(node, 'handle');
      const marks = normalizeMarks(node.marks, false);
      out.push(
        typeof handle === 'string' && HANDLE_PATTERN.test(handle)
          ? withMarks({ type: 'mention', attrs: { handle } }, marks)
          : withMarks({ type: 'text', text: `@${str(handle)}` }, marks),
      );
    } else {
      out.push(node);
    }
  }
  return mergeText(out);
}

const sharedMarks = (a: DocMark[] | undefined, b: DocMark[] | undefined): DocMark[] => {
  const keys = new Set((b ?? []).map(markKey));
  return (a ?? []).filter((m) => keys.has(markKey(m)));
};

/** Moves whitespace off the edges of marks and trims line edges, until nothing changes. */
function trimInline(input: DocNode[]): DocNode[] {
  let nodes = input;
  for (let round = 0; round < 50; round++) {
    const before = JSON.stringify(nodes);
    nodes = trimOnce(nodes);
    if (JSON.stringify(nodes) === before) break;
  }
  return nodes;
}

function trimOnce(nodes: DocNode[]): DocNode[] {
  const out: DocNode[] = [];
  const isBreak = (n: DocNode | undefined) => n?.type === 'hardBreak';
  for (let i = 0; i < nodes.length; i++) {
    const node = nodes[i] as DocNode;
    if (!isText(node) || hasCode(node)) {
      out.push(node);
      continue;
    }
    const prev = out.at(-1);
    const next = nodes[i + 1];
    const lineStart = prev === undefined || isBreak(prev);
    const lineEnd = next === undefined || isBreak(next);
    let value = node.text;
    // line edges: whitespace goes (a code span's own whitespace is never touched)
    if (lineStart) value = value.replace(/^\s+/, '');
    if (lineEnd) value = value.replace(/\s+$/, '');
    if (value === '') continue;
    // mark edges: whitespace moves outside a mark that starts or ends on it
    const prevMarks = lineStart ? undefined : prev.marks;
    const nextMarks = lineEnd ? undefined : next.marks;
    const starting = (node.marks ?? []).filter(
      (m) => !(prevMarks ?? []).some((p) => markKey(p) === markKey(m)),
    );
    const ending = (node.marks ?? []).filter(
      (m) => !(nextMarks ?? []).some((p) => markKey(p) === markKey(m)),
    );
    const lead = /^\s+/.exec(value)?.[0] ?? '';
    if (lead !== '' && starting.length > 0 && !lineStart) {
      out.push(withMarks({ type: 'text', text: lead }, sharedMarks(node.marks, prevMarks)));
      value = value.slice(lead.length);
      if (value === '') continue;
    }
    const tail = /\s+$/.exec(value)?.[0] ?? '';
    if (tail !== '' && ending.length > 0 && !lineEnd) {
      out.push(
        withMarks(
          { type: 'text', text: value.slice(0, value.length - tail.length) },
          node.marks ?? [],
        ),
      );
      out.push(withMarks({ type: 'text', text: tail }, sharedMarks(node.marks, nextMarks)));
      continue;
    }
    out.push(withMarks({ type: 'text', text: value }, node.marks ?? []));
  }
  // hard breaks never start or end a block
  while (isBreak(out[0])) out.shift();
  while (isBreak(out.at(-1))) out.pop();
  return mergeText(out);
}

/** A mention whose neighbours would change what the `@handle` scanner reads becomes plain text. */
function settleMentions(nodes: DocNode[]): DocNode[] {
  const out: DocNode[] = [];
  nodes.forEach((node, i) => {
    if (node.type !== 'mention') {
      out.push(node);
      return;
    }
    const handle = String(attrOf(node, 'handle'));
    const key = marksKey(node.marks);
    const prev = out.at(-1);
    const next = nodes[i + 1];
    let before = '';
    if (prev !== undefined && marksKey(prev.marks) === key) {
      if (isText(prev)) before = Array.from(prev.text).at(-1) ?? '';
      else if (prev.type === 'mention') before = 'a';
    }
    let after = '';
    if (next !== undefined && marksKey(next.marks) === key) {
      if (isText(next)) after = next.text;
      else if (next.type === 'mention') after = '@';
    }
    if (matchMention(`@${handle}${after}`, 0, before) === handle) out.push(node);
    else out.push(withMarks({ type: 'text', text: `@${handle}` }, node.marks ?? []));
  });
  return mergeText(out);
}

interface InlineOptions {
  /** Headings and summaries are one line. */
  singleLine?: boolean;
  /** Inside a table cell. */
  inCell?: boolean;
}

function canonInline(
  content: DocNode[] | undefined,
  options: InlineOptions = {},
): DocNode[] | undefined {
  let nodes = expandInline(content, options.inCell === true);
  if (options.singleLine === true) {
    nodes = mergeText(nodes.map((n) => (n.type === 'hardBreak' ? { type: 'text', text: ' ' } : n)));
  }
  nodes = trimInline(nodes);
  // converting a mention to text can create text that needs trimming or a neighbour check again
  for (let round = 0; round < 5; round++) {
    const settled = settleMentions(nodes);
    if (JSON.stringify(settled) === JSON.stringify(nodes)) break;
    nodes = trimInline(settled);
  }
  return nodes.length > 0 ? nodes : undefined;
}

// ---------------------------------------------------------------- blocks

/**
 * A paragraph that is one `harness-file:<uuid>` link around plain text is the Markdown of a
 * `harnessFile` block, so that is what it is (the parser reads it the same way).
 */
function fileParagraph(content: DocNode[] | undefined, id: unknown): DocNode | null {
  if (content === undefined || content.length === 0) return null;
  let href: string | undefined;
  for (const node of content) {
    const link = node.marks?.find((m) => m.type === 'link');
    const h = link?.attrs?.['href'];
    if (!isText(node) || typeof h !== 'string' || (href !== undefined && href !== h)) return null;
    href = h;
  }
  if (href === undefined || !href.startsWith('harness-file:') || !isUuid(href.slice(13)))
    return null;
  const name = oneLine(content.map((n) => n.text ?? '').join(''));
  return withAttrs({ type: 'harnessFile' }, { id, file_id: href.slice(13), name: name ?? '' });
}

const isEmptyParagraph = (n: DocNode): boolean =>
  n.type === 'paragraph' && (n.content === undefined || n.content.length === 0);

function mergeLists(nodes: DocNode[]): DocNode[] {
  const out: DocNode[] = [];
  for (const node of nodes) {
    const last = out.at(-1);
    if (last !== undefined && TEXT_LIST.has(node.type) && last.type === node.type) {
      out[out.length - 1] = {
        ...last,
        content: [...(last.content ?? []), ...(node.content ?? [])],
      };
    } else {
      out.push(node);
    }
  }
  return out;
}

/** The children of a container: canonical blocks, no removable empty paragraphs, lists merged. */
function canonBlocks(content: DocNode[] | undefined): DocNode[] {
  const out: DocNode[] = [];
  for (const node of content ?? []) out.push(...canonBlock(node));
  return mergeLists(out.filter((n) => !isEmptyParagraph(n)));
}

const required = (blocks: DocNode[]): DocNode[] =>
  blocks.length > 0 ? blocks : [emptyParagraph()];

/** A list item's required first paragraph. */
const itemContent = (blocks: DocNode[]): DocNode[] =>
  blocks[0]?.type === 'paragraph' ? blocks : [emptyParagraph(), ...blocks];

function codeBlock(node: DocNode): DocNode {
  const raw = (node.content ?? []).map((n) => n.text ?? '').join('');
  const text = raw.replace(/\r\n|\r/g, '\n');
  const lang = attrOf(node, 'language');
  const language = typeof lang === 'string' && /^[^\s`]+$/.test(lang) ? lang : null;
  const reserved = reservedFenceNode(language, text);
  if (reserved !== null) return reserved; // step 9
  const base = withAttrs({ type: 'codeBlock' }, { id: attrOf(node, 'id'), language });
  return text === '' ? base : { ...base, content: [{ type: 'text', text }] };
}

/** Block ids ride along untouched (they are not part of the Markdown form). */
const idAttr = (node: DocNode): Record<string, unknown> => ({ id: attrOf(node, 'id') });

function canonBlock(node: DocNode): DocNode[] {
  switch (node.type) {
    case 'paragraph': {
      const content = canonInline(node.content);
      const file = fileParagraph(content, attrOf(node, 'id'));
      if (file !== null) return [file];
      return [withAttrs({ type: 'paragraph', ...(content ? { content } : {}) }, idAttr(node))];
    }
    case 'heading': {
      const content = canonInline(node.content, { singleLine: true });
      const raw = Number(attrOf(node, 'level'));
      const level = Number.isFinite(raw) ? Math.min(3, Math.max(1, Math.trunc(raw))) : 1;
      return [
        withAttrs(
          { type: 'heading', ...(content ? { content } : {}) },
          {
            ...idAttr(node),
            level: level === 1 ? null : level,
          },
        ),
      ];
    }
    case 'codeBlock':
      return [codeBlock(node)];
    case 'horizontalRule':
      return [withAttrs({ type: 'horizontalRule' }, idAttr(node))];
    case 'blockquote':
      return [
        withAttrs(
          { type: 'blockquote', content: required(canonBlocks(node.content)) },
          idAttr(node),
        ),
      ];
    case 'callout': {
      const variant = String(attrOf(node, 'variant'));
      return [
        withAttrs(
          { type: 'callout', content: required(canonBlocks(node.content)) },
          {
            ...idAttr(node),
            variant:
              (CALLOUT_VARIANTS as readonly string[]).includes(variant) && variant !== 'info'
                ? variant
                : null,
          },
        ),
      ];
    }
    case 'bulletList':
    case 'taskList':
    case 'orderedList': {
      const items = (node.content ?? []).flatMap(canonItem(node.type === 'taskList'));
      if (items.length === 0) return [];
      const start = Number(attrOf(node, 'start'));
      return [
        withAttrs(
          { type: node.type, content: items },
          {
            ...idAttr(node),
            start:
              node.type === 'orderedList' &&
              Number.isInteger(start) &&
              start >= 0 &&
              start <= 999999999 &&
              start !== 1
                ? start
                : null,
          },
        ),
      ];
    }
    case 'table':
      return [canonTable(node)];
    case 'details': {
      const [summary, body] = node.content ?? [];
      const text = (summary?.content ?? []).map((n) => n.text ?? '').join('');
      const line = oneLine(text);
      return [
        withAttrs(
          {
            type: 'details',
            content: [
              {
                type: 'detailsSummary',
                ...(line === null ? {} : { content: [{ type: 'text', text: line }] }),
              },
              { type: 'detailsContent', content: required(canonBlocks(body?.content)) },
            ],
          },
          idAttr(node),
        ),
      ];
    }
    case 'entityCard': {
      const ref =
        typeof attrOf(node, 'ref') === 'string'
          ? canonicalRef(attrOf(node, 'ref') as string)
          : null;
      if (ref === null)
        return [
          codeBlock({
            type: 'codeBlock',
            attrs: { language: 'harness-embed' },
            content: [{ type: 'text', text: str(attrOf(node, 'ref')) }],
          }),
        ];
      return [withAttrs({ type: 'entityCard' }, { ...idAttr(node), ref })];
    }
    case 'childPage': {
      const key =
        typeof attrOf(node, 'note_id') === 'string'
          ? pageKey(attrOf(node, 'note_id') as string)
          : null;
      if (key === null)
        return [
          codeBlock({
            type: 'codeBlock',
            attrs: { language: 'harness-subpage' },
            content: [{ type: 'text', text: str(attrOf(node, 'note_id')) }],
          }),
        ];
      return [withAttrs({ type: 'childPage' }, { ...idAttr(node), note_id: key })];
    }
    case 'harnessImage':
      return [
        withAttrs(
          { type: 'harnessImage' },
          {
            ...idAttr(node),
            file_id: attrOf(node, 'file_id'),
            alt: oneLine(attrOf(node, 'alt')),
            caption: oneLine(attrOf(node, 'caption')),
            width: attrOf(node, 'width'),
          },
        ),
      ];
    case 'harnessFile':
      return [
        withAttrs(
          { type: 'harnessFile' },
          {
            ...idAttr(node),
            file_id: attrOf(node, 'file_id'),
            name: oneLine(attrOf(node, 'name')) ?? '',
            size: attrOf(node, 'size'),
          },
        ),
      ];
    default:
      return [node];
  }
}

const canonItem =
  (task: boolean) =>
  (node: DocNode): DocNode[] => {
    const blocks = itemContent(canonBlocks(node.content));
    // a task item that is only an empty paragraph is written `- [ ]`, which reads back as that item
    const checked = task && attrOf(node, 'checked') === true;
    return [
      withAttrs(
        { type: task ? 'taskItem' : 'listItem', content: blocks },
        {
          ...idAttr(node),
          checked: checked ? true : null,
        },
      ),
    ];
  };

// ---------------------------------------------------------------- tables (step 4)

interface Cell {
  node: DocNode | null;
}

function canonTable(table: DocNode): DocNode {
  const rows = table.content ?? [];
  // place every cell on a grid, honouring spans, so merged cells split into single cells
  const grid: (Cell | undefined)[][] = [];
  rows.forEach((row, r) => {
    const cells = (grid[r] ??= []);
    let c = 0;
    for (const cell of row.content ?? []) {
      while (cells[c] !== undefined) c++;
      const colspan = Math.max(1, Math.trunc(Number(attrOf(cell, 'colspan') ?? 1)) || 1);
      const rowspan = Math.max(1, Math.trunc(Number(attrOf(cell, 'rowspan') ?? 1)) || 1);
      for (let dr = 0; dr < rowspan; dr++) {
        grid[r + dr] ??= [];
        for (let dc = 0; dc < colspan; dc++) {
          (grid[r + dr] as (Cell | undefined)[])[c + dc] = {
            node: dr === 0 && dc === 0 ? cell : null,
          };
        }
      }
      c += colspan;
    }
  });
  const height = rows.length;
  const width = Math.max(1, ...grid.slice(0, Math.max(height, grid.length)).map((g) => g.length));
  const aligns: (string | null)[] = [];
  for (let c = 0; c < width; c++) {
    const first = (grid[0] as (Cell | undefined)[])[c]?.node ?? null;
    const align = first === null ? null : attrOf(first, 'align');
    aligns.push(align === 'left' || align === 'center' || align === 'right' ? align : null);
  }
  const out: DocNode[] = [];
  for (let r = 0; r < Math.max(height, 1); r++) {
    const cells: DocNode[] = [];
    for (let c = 0; c < width; c++) {
      const source = grid[r]?.[c]?.node ?? null;
      const para = source?.content?.[0];
      const content = para === undefined ? undefined : canonInline(para.content, { inCell: true });
      const spanned =
        source !== null &&
        (Number(attrOf(source, 'colspan') ?? 1) !== 1 ||
          Number(attrOf(source, 'rowspan') ?? 1) !== 1);
      const colwidth = source === null || spanned ? null : attrOf(source, 'colwidth');
      cells.push(
        withAttrs(
          {
            type: r === 0 ? 'tableHeader' : 'tableCell',
            content: [content ? { type: 'paragraph', content } : emptyParagraph()],
          },
          { align: aligns[c], colwidth },
        ),
      );
    }
    out.push({ type: 'tableRow', content: cells });
  }
  return withAttrs({ type: 'table', content: out }, idAttr(table));
}

// ---------------------------------------------------------------- public

/**
 * marked expands every tab on the later lines of a list item to four spaces, so code (a block or
 * a span) inside a list item cannot carry a tab through Markdown: it is written as four spaces.
 */
function detab(node: DocNode, inList: boolean): DocNode {
  const nested = inList || node.type === 'listItem' || node.type === 'taskItem';
  if (nested && isText(node) && (node.type === 'codeBlock' || hasCode(node))) {
    return { ...node, text: node.text.replace(/\t/g, '    ') };
  }
  if (nested && node.type === 'codeBlock') {
    return {
      ...node,
      content: (node.content ?? []).map((n) =>
        isText(n) ? { ...n, text: n.text.replace(/\t/g, '    ') } : n,
      ),
    };
  }
  return node.content === undefined
    ? node
    : { ...node, content: node.content.map((n) => detab(n, nested)) };
}

/** Maps any valid document into the canonical domain (plan D14). Idempotent. */
export function canonicalizeDoc(doc: DocNode): DocNode {
  return detab({ type: 'doc', content: required(canonBlocks(doc.content)) }, false);
}
