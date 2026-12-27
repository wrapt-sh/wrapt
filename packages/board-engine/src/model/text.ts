import * as Y from 'yjs';
import { isRecord } from './types.ts';

/** Marks of the `harness-board-text` schema carried as `Y.XmlText` attributes. */
export interface TextMarks {
  bold?: boolean;
  italic?: boolean;
  strike?: boolean;
  link?: string;
}

export type InlineNode =
  { kind: 'text'; text: string; marks?: TextMarks } | { kind: 'ref'; ref: string; label: string };

export interface ParagraphBlock {
  kind: 'paragraph';
  content: InlineNode[];
}

/** `bulletList > listItem > paragraph`: one entry of `items` per list item. */
export interface BulletListBlock {
  kind: 'bulletList';
  items: InlineNode[][];
}

export type TextBlock = ParagraphBlock | BulletListBlock;

type XmlParent = Y.XmlFragment | Y.XmlElement;

function inTransaction(fragment: Y.XmlFragment, run: () => void): void {
  const doc = fragment.doc;
  if (!doc) throw new Error('The text fragment is not part of a document');
  doc.transact(run);
}

function marksToAttributes(marks: TextMarks | undefined): Record<string, unknown> {
  const attributes: Record<string, unknown> = {};
  if (!marks) return attributes;
  if (marks.bold === true) attributes['bold'] = {};
  if (marks.italic === true) attributes['italic'] = {};
  if (marks.strike === true) attributes['strike'] = {};
  if (marks.link !== undefined) attributes['link'] = { href: marks.link };
  return attributes;
}

function attributesToMarks(attributes: unknown): TextMarks | undefined {
  if (!isRecord(attributes)) return undefined;
  const marks: TextMarks = {};
  if (attributes['bold'] !== undefined) marks.bold = true;
  if (attributes['italic'] !== undefined) marks.italic = true;
  if (attributes['strike'] !== undefined) marks.strike = true;
  const link = attributes['link'];
  if (isRecord(link) && typeof link['href'] === 'string') marks.link = link['href'];
  return Object.keys(marks).length > 0 ? marks : undefined;
}

function fillParagraph(paragraph: Y.XmlElement, content: readonly InlineNode[]): void {
  let current: Y.XmlText | undefined;
  for (const node of content) {
    if (node.kind === 'text') {
      if (node.text === '') continue;
      if (!current) {
        current = new Y.XmlText();
        paragraph.insert(paragraph.length, [current]);
      }
      current.insert(current.length, node.text, marksToAttributes(node.marks));
    } else {
      const chip = new Y.XmlElement('entityRef');
      paragraph.insert(paragraph.length, [chip]);
      chip.setAttribute('ref', node.ref);
      chip.setAttribute('label', node.label);
      current = undefined;
    }
  }
}

function writeParagraph(
  parent: XmlParent,
  content: readonly InlineNode[],
  at: number = parent.length,
): void {
  const paragraph = new Y.XmlElement('paragraph');
  parent.insert(at, [paragraph]);
  fillParagraph(paragraph, content);
}

function writeListItem(list: Y.XmlElement, content: readonly InlineNode[], at: number): void {
  const listItem = new Y.XmlElement('listItem');
  list.insert(at, [listItem]);
  writeParagraph(listItem, content);
}

function writeBlock(fragment: Y.XmlFragment, block: TextBlock, at: number = fragment.length): void {
  if (block.kind === 'paragraph') {
    writeParagraph(fragment, block.content, at);
    return;
  }
  const list = new Y.XmlElement('bulletList');
  fragment.insert(at, [list]);
  block.items.forEach((item, index) => {
    writeListItem(list, item, index);
  });
}

/** Replaces the whole fragment with the given blocks. */
export function setRichText(fragment: Y.XmlFragment, blocks: readonly TextBlock[]): void {
  inTransaction(fragment, () => {
    fragment.delete(0, fragment.length);
    for (const block of blocks) writeBlock(fragment, block);
  });
}

function readInline(paragraph: Y.XmlElement): InlineNode[] {
  const content: InlineNode[] = [];
  for (const child of paragraph.toArray()) {
    if (child instanceof Y.XmlText) {
      const delta: unknown = child.toDelta();
      if (!Array.isArray(delta)) continue;
      for (const op of delta as unknown[]) {
        if (!isRecord(op) || typeof op['insert'] !== 'string') continue;
        const marks = attributesToMarks(op['attributes']);
        content.push(
          marks
            ? { kind: 'text', text: op['insert'], marks }
            : { kind: 'text', text: op['insert'] },
        );
      }
    } else if (child instanceof Y.XmlElement && child.nodeName === 'entityRef') {
      const ref: unknown = child.getAttribute('ref');
      const label: unknown = child.getAttribute('label');
      if (typeof ref === 'string') {
        content.push({ kind: 'ref', ref, label: typeof label === 'string' ? label : '' });
      }
    }
  }
  return content;
}

/** Reads the fragment as blocks. Unknown elements are skipped. */
export function getRichText(fragment: Y.XmlFragment): TextBlock[] {
  const blocks: TextBlock[] = [];
  for (const node of fragment.toArray()) {
    if (!(node instanceof Y.XmlElement)) continue;
    if (node.nodeName === 'paragraph') {
      blocks.push({ kind: 'paragraph', content: readInline(node) });
    } else if (node.nodeName === 'bulletList') {
      const items: InlineNode[][] = [];
      for (const listItem of node.toArray()) {
        if (!(listItem instanceof Y.XmlElement)) continue;
        for (const paragraph of listItem.toArray()) {
          if (paragraph instanceof Y.XmlElement && paragraph.nodeName === 'paragraph') {
            items.push(readInline(paragraph));
          }
        }
      }
      blocks.push({ kind: 'bulletList', items });
    }
  }
  return blocks;
}

function inlineToPlain(content: readonly InlineNode[]): string {
  return content
    .map((node) => (node.kind === 'text' ? node.text : node.label !== '' ? node.label : node.ref))
    .join('');
}

/** Plain-text projection: one line per paragraph or list item, chips as their label. */
export function getPlainText(fragment: Y.XmlFragment): string {
  const lines: string[] = [];
  for (const block of getRichText(fragment)) {
    if (block.kind === 'paragraph') lines.push(inlineToPlain(block.content));
    else for (const item of block.items) lines.push(inlineToPlain(item));
  }
  return lines.join('\n');
}

export function textLength(fragment: Y.XmlFragment): number {
  return getPlainText(fragment).length;
}

// The text node of a fragment that is exactly one paragraph with unformatted text, if it is.
function soleTextNode(fragment: Y.XmlFragment): Y.XmlText | undefined {
  if (fragment.length !== 1) return undefined;
  const paragraph = fragment.get(0);
  if (!(paragraph instanceof Y.XmlElement) || paragraph.nodeName !== 'paragraph') return undefined;
  if (paragraph.length === 0) {
    const created = new Y.XmlText();
    paragraph.insert(0, [created]);
    return created;
  }
  const only = paragraph.length === 1 ? paragraph.get(0) : undefined;
  if (!(only instanceof Y.XmlText)) return undefined;
  const delta: unknown = only.toDelta();
  if (!Array.isArray(delta)) return undefined;
  for (const op of delta as unknown[]) {
    if (!isRecord(op) || typeof op['insert'] !== 'string') return undefined;
    if (isRecord(op['attributes']) && Object.keys(op['attributes']).length > 0) return undefined;
  }
  return only;
}

function currentText(node: Y.XmlText): string {
  const delta: unknown = node.toDelta();
  let text = '';
  if (Array.isArray(delta)) {
    for (const op of delta as unknown[]) {
      if (isRecord(op) && typeof op['insert'] === 'string') text += op['insert'];
    }
  }
  return text;
}

function isHighSurrogate(code: number): boolean {
  return code >= 0xd800 && code <= 0xdbff;
}

function isLowSurrogate(code: number): boolean {
  return code >= 0xdc00 && code <= 0xdfff;
}

// Replaces the text with the smallest delete and insert around the common prefix and suffix, so
// concurrent typing elsewhere in the same text still merges.
function diffReplace(node: Y.XmlText, next: string): void {
  const current = currentText(node);
  if (current === next) return;
  let prefix = 0;
  const max = Math.min(current.length, next.length);
  while (prefix < max && current.charCodeAt(prefix) === next.charCodeAt(prefix)) prefix += 1;
  if (prefix > 0 && isHighSurrogate(current.charCodeAt(prefix - 1))) prefix -= 1;
  let suffix = 0;
  while (
    suffix < max - prefix &&
    current.charCodeAt(current.length - 1 - suffix) === next.charCodeAt(next.length - 1 - suffix)
  ) {
    suffix += 1;
  }
  if (suffix > 0 && isLowSurrogate(current.charCodeAt(current.length - suffix))) suffix -= 1;
  const removed = current.length - prefix - suffix;
  if (removed > 0) node.delete(prefix, removed);
  const inserted = next.slice(prefix, next.length - suffix);
  if (inserted !== '') node.insert(prefix, inserted, {});
}

/**
 * Sets the text: one paragraph per line. A single line over a fragment that is already one plain
 * paragraph is applied as a minimal edit (the plain-text fast path).
 */
export function setPlainText(fragment: Y.XmlFragment, text: string): void {
  inTransaction(fragment, () => {
    const lines = text.split('\n');
    if (lines.length === 1) {
      const node = soleTextNode(fragment);
      if (node) {
        diffReplace(node, text);
        return;
      }
    }
    fragment.delete(0, fragment.length);
    for (const line of lines) {
      writeParagraph(fragment, line === '' ? [] : [{ kind: 'text', text: line }]);
    }
  });
}

// Minimal-edit patching -------------------------------------------------------------------------

function inlineKey(node: InlineNode): string {
  if (node.kind === 'ref') return `r:${node.ref}\u0000${node.label}`;
  const marks = node.marks;
  return [
    marks?.bold === true ? 'b' : '',
    marks?.italic === true ? 'i' : '',
    marks?.strike === true ? 's' : '',
    marks?.link !== undefined ? `l${marks.link}` : '',
  ].join('|');
}

function normalizeInline(content: readonly InlineNode[]): InlineNode[] {
  const result: InlineNode[] = [];
  for (const node of content) {
    if (node.kind === 'text') {
      if (node.text === '') continue;
      const last = result[result.length - 1];
      if (last?.kind === 'text' && inlineKey(last) === inlineKey(node)) {
        last.text += node.text;
        continue;
      }
      const marks = attributesToMarks(marksToAttributes(node.marks));
      result.push(
        marks ? { kind: 'text', text: node.text, marks } : { kind: 'text', text: node.text },
      );
    } else {
      result.push({ ...node });
    }
  }
  return result;
}

/**
 * The canonical form of blocks for comparing: adjacent text runs with the same marks merge, empty
 * runs and empty lists vanish, and nothing at all is one empty paragraph.
 */
export function normalizeBlocks(blocks: readonly TextBlock[]): TextBlock[] {
  const result: TextBlock[] = [];
  for (const block of blocks) {
    if (block.kind === 'paragraph') {
      result.push({ kind: 'paragraph', content: normalizeInline(block.content) });
    } else if (block.items.length > 0) {
      result.push({ kind: 'bulletList', items: block.items.map((item) => normalizeInline(item)) });
    }
  }
  return result.length > 0 ? result : [{ kind: 'paragraph', content: [] }];
}

/** Whether two sets of blocks are the same text with the same marks. */
export function blocksEqual(a: readonly TextBlock[], b: readonly TextBlock[]): boolean {
  return JSON.stringify(normalizeBlocks(a)) === JSON.stringify(normalizeBlocks(b));
}

function contentEqual(a: readonly InlineNode[], b: readonly InlineNode[]): boolean {
  return JSON.stringify(normalizeInline(a)) === JSON.stringify(normalizeInline(b));
}

function blockEqual(a: TextBlock, b: TextBlock): boolean {
  return blocksEqual([a], [b]) && a.kind === b.kind;
}

function inlineText(content: readonly InlineNode[]): string {
  let text = '';
  for (const node of content) if (node.kind === 'text') text += node.text;
  return text;
}

// One entry per UTF-16 unit of the marks the content carries there.
function markKeys(content: readonly InlineNode[]): TextMarks[] {
  const keys: TextMarks[] = [];
  for (const node of content) {
    if (node.kind !== 'text') continue;
    for (let index = 0; index < node.text.length; index += 1) keys.push(node.marks ?? {});
  }
  return keys;
}

function marksSame(a: TextMarks, b: TextMarks): boolean {
  return (
    (a.bold === true) === (b.bold === true) &&
    (a.italic === true) === (b.italic === true) &&
    (a.strike === true) === (b.strike === true) &&
    a.link === b.link
  );
}

function formatAttributes(marks: TextMarks): Record<string, unknown> {
  return {
    bold: marks.bold === true ? {} : null,
    italic: marks.italic === true ? {} : null,
    strike: marks.strike === true ? {} : null,
    link: marks.link !== undefined ? { href: marks.link } : null,
  };
}

function nodeContent(node: Y.XmlText): InlineNode[] {
  const content: InlineNode[] = [];
  const delta: unknown = node.toDelta();
  if (!Array.isArray(delta)) return content;
  for (const op of delta as unknown[]) {
    if (!isRecord(op) || typeof op['insert'] !== 'string') continue;
    const marks = attributesToMarks(op['attributes']);
    content.push(
      marks ? { kind: 'text', text: op['insert'], marks } : { kind: 'text', text: op['insert'] },
    );
  }
  return content;
}

// Edits one text node to `next`: a minimal text diff, then the marks of the ranges that differ.
function patchTextNode(node: Y.XmlText, next: readonly InlineNode[]): void {
  diffReplace(node, inlineText(next));
  const before = markKeys(nodeContent(node));
  const after = markKeys(next);
  let start = 0;
  while (start < after.length) {
    const wanted = after[start] ?? {};
    if (marksSame(before[start] ?? {}, wanted)) {
      start += 1;
      continue;
    }
    let end = start + 1;
    while (
      end < after.length &&
      marksSame(after[end] ?? {}, wanted) &&
      !marksSame(before[end] ?? {}, wanted)
    ) {
      end += 1;
    }
    node.format(start, end - start, formatAttributes(wanted));
    start = end;
  }
}

interface ParagraphShape {
  // The text nodes between chips, with the child index where each group starts.
  groups: { index: number; nodes: Y.XmlText[] }[];
  chips: string[];
}

function shapeOf(paragraph: Y.XmlElement): ParagraphShape | undefined {
  const shape: ParagraphShape = { groups: [{ index: 0, nodes: [] }], chips: [] };
  const children = paragraph.toArray();
  for (let index = 0; index < children.length; index += 1) {
    const child = children[index];
    if (child instanceof Y.XmlText) {
      shape.groups[shape.groups.length - 1]?.nodes.push(child);
    } else if (child instanceof Y.XmlElement && child.nodeName === 'entityRef') {
      const ref: unknown = child.getAttribute('ref');
      const label: unknown = child.getAttribute('label');
      if (typeof ref !== 'string') return undefined;
      shape.chips.push(
        inlineKey({ kind: 'ref', ref, label: typeof label === 'string' ? label : '' }),
      );
      shape.groups.push({ index: index + 1, nodes: [] });
    } else {
      return undefined;
    }
  }
  return shape;
}

// Rewrites one paragraph to `next` with the least change. When the chips are the same, the text
// between them is edited in place, node by node (minimal text diff, then marks), and the chips stay
// untouched, so a peer typing elsewhere in the paragraph merges. A changed set of chips, or text
// split over several nodes, rewrites the paragraph.
function patchParagraph(paragraph: Y.XmlElement, next: readonly InlineNode[]): void {
  const shape = shapeOf(paragraph);
  const groups: InlineNode[][] = [[]];
  const chips: string[] = [];
  for (const node of next) {
    if (node.kind === 'ref') {
      chips.push(inlineKey(node));
      groups.push([]);
    } else {
      groups[groups.length - 1]?.push(node);
    }
  }
  if (
    !shape ||
    shape.chips.length !== chips.length ||
    shape.chips.some((chip, index) => chip !== chips[index]) ||
    shape.groups.some((group) => group.nodes.length > 1)
  ) {
    paragraph.delete(0, paragraph.length);
    fillParagraph(paragraph, next);
    return;
  }
  // Right to left, so inserting a text node does not shift the indexes still to be used.
  for (let at = shape.groups.length - 1; at >= 0; at -= 1) {
    const group = shape.groups[at];
    const wanted = groups[at] ?? [];
    if (!group) continue;
    let node = group.nodes[0];
    if (!node) {
      if (inlineText(wanted) === '') continue;
      node = new Y.XmlText();
      paragraph.insert(group.index, [node]);
    }
    patchTextNode(node, wanted);
  }
}

function commonPrefix<T>(a: readonly T[], b: readonly T[], same: (x: T, y: T) => boolean): number {
  let count = 0;
  const max = Math.min(a.length, b.length);
  while (count < max && same(a[count] as T, b[count] as T)) count += 1;
  return count;
}

function commonSuffix<T>(
  a: readonly T[],
  b: readonly T[],
  skip: number,
  same: (x: T, y: T) => boolean,
): number {
  let count = 0;
  const max = Math.min(a.length, b.length) - skip;
  while (count < max && same(a[a.length - 1 - count] as T, b[b.length - 1 - count] as T)) {
    count += 1;
  }
  return count;
}

// The list items as Y elements when each is exactly one paragraph (else undefined).
function plainListItems(list: Y.XmlElement): Y.XmlElement[] | undefined {
  const items: Y.XmlElement[] = [];
  for (const child of list.toArray()) {
    if (!(child instanceof Y.XmlElement) || child.nodeName !== 'listItem') return undefined;
    if (child.length !== 1) return undefined;
    const paragraph = child.get(0);
    if (!(paragraph instanceof Y.XmlElement) || paragraph.nodeName !== 'paragraph')
      return undefined;
    items.push(child);
  }
  return items;
}

function patchList(
  list: Y.XmlElement,
  current: readonly InlineNode[][],
  next: readonly InlineNode[][],
): boolean {
  const items = plainListItems(list);
  if (!items || items.length !== current.length) return false;
  const start = commonPrefix(current, next, contentEqual);
  const tail = commonSuffix(current, next, start, contentEqual);
  const removed = current.length - start - tail;
  const added = next.slice(start, next.length - tail);
  if (removed === 1 && added.length === 1) {
    const paragraph = items[start]?.get(0);
    if (paragraph instanceof Y.XmlElement) patchParagraph(paragraph, added[0] ?? []);
    return true;
  }
  if (removed > 0) list.delete(start, removed);
  added.forEach((item, index) => {
    writeListItem(list, item, start + index);
  });
  return true;
}

/**
 * Makes the fragment read as `next` with the least change: the blocks that stay equal are left
 * alone, a single changed paragraph (or list item) is edited in place, the rest is replaced. Typing
 * in one paragraph while a peer types in another therefore merges. An empty fragment is only ever
 * written, never replaced. Fragments with elements this model does not know are rewritten whole.
 */
export function patchRichText(fragment: Y.XmlFragment, next: readonly TextBlock[]): void {
  inTransaction(fragment, () => {
    const elements = fragment.toArray();
    const known = elements.every(
      (node) =>
        node instanceof Y.XmlElement &&
        (node.nodeName === 'paragraph' || node.nodeName === 'bulletList'),
    );
    const target = normalizeBlocks(next);
    if (!known) {
      fragment.delete(0, fragment.length);
      target.forEach((block, index) => {
        writeBlock(fragment, block, index);
      });
      return;
    }
    const current = getRichText(fragment);
    const start = commonPrefix(current, target, blockEqual);
    const tail = commonSuffix(current, target, start, blockEqual);
    const removed = current.length - start - tail;
    const added = target.slice(start, target.length - tail);
    if (removed === 1 && added.length === 1) {
      const element = elements[start] as Y.XmlElement;
      const before = current[start];
      const after = added[0];
      if (before?.kind === 'paragraph' && after?.kind === 'paragraph') {
        patchParagraph(element, after.content);
        return;
      }
      if (
        before?.kind === 'bulletList' &&
        after?.kind === 'bulletList' &&
        patchList(element, before.items, after.items)
      ) {
        return;
      }
    }
    if (removed > 0) fragment.delete(start, removed);
    added.forEach((block, index) => {
      writeBlock(fragment, block, start + index);
    });
  });
}
