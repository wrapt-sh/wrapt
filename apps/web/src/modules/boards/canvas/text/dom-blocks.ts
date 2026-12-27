import type { InlineNode, TextBlock, TextMarks } from '@wrapt/board-engine';

/*
 * The text editor of an item is a plain `contenteditable` element. The browser edits its DOM
 * natively; this module reads that DOM back as the engine's text blocks (what the item's `tx`
 * fragment holds) and builds the DOM from blocks. Only what the format knows survives the read:
 * paragraphs, bullet lists, bold, italic, strike, links and entity chips. Everything else a browser
 * or a paste may produce (spans, fonts, styles, headings) is flattened to its text.
 */

/** A link target the board keeps: http, https, mailto or a path on this site. */
export function safeHref(value: string | null | undefined): string | undefined {
  const href = (value ?? '').trim();
  if (href === '') return undefined;
  if (href.startsWith('/') && !href.startsWith('//')) return href;
  return /^(https?:\/\/|mailto:)/i.test(href) ? href : undefined;
}

const BLOCK_TAGS = new Set(['DIV', 'P', 'H1', 'H2', 'H3', 'H4', 'H5', 'H6', 'BLOCKQUOTE', 'PRE']);

interface Line {
  list: boolean;
  content: InlineNode[];
}

function cleanText(value: string): string {
  return value.replace(/\u00a0/g, ' ').replace(/[\r\n]+/g, ' ');
}

function marksFor(element: Element, marks: TextMarks): TextMarks {
  switch (element.tagName) {
    case 'B':
    case 'STRONG':
      return { ...marks, bold: true };
    case 'I':
    case 'EM':
      return { ...marks, italic: true };
    case 'S':
    case 'STRIKE':
    case 'DEL':
      return { ...marks, strike: true };
    case 'A': {
      const href = safeHref(element.getAttribute('href'));
      return href === undefined ? marks : { ...marks, link: href };
    }
    default:
      return marks;
  }
}

function hasMarks(marks: TextMarks): boolean {
  return Object.keys(marks).length > 0;
}

// Adds a text run, joining it to the one before when the marks are the same.
function pushText(content: InlineNode[], text: string, marks: TextMarks): void {
  const last = content[content.length - 1];
  if (last?.kind === 'text' && JSON.stringify(last.marks ?? {}) === JSON.stringify(marks)) {
    last.text += text;
    return;
  }
  content.push(hasMarks(marks) ? { kind: 'text', text, marks } : { kind: 'text', text });
}

/** Reads the editor's DOM as blocks. An empty editor is one empty paragraph. */
export function domToBlocks(root: HTMLElement): TextBlock[] {
  const lines: Line[] = [];
  let open: Line | null = null;

  const begin = (list: boolean): void => {
    if (open !== null && open.content.length === 0) {
      open.list = list;
      return;
    }
    if (open !== null) lines.push(open);
    open = { list, content: [] };
  };
  const end = (): void => {
    if (open !== null) lines.push(open);
    open = null;
  };
  const current = (list: boolean): Line => {
    open ??= { list, content: [] };
    return open;
  };

  const walk = (node: Node, marks: TextMarks, list: boolean): void => {
    if (node.nodeType === Node.TEXT_NODE) {
      const text = cleanText(node.textContent ?? '');
      if (text === '') return;
      pushText(current(list).content, text, marks);
      return;
    }
    if (!(node instanceof Element)) return;
    if (node.tagName === 'BR') {
      // A br that ends its block is the browser's placeholder; elsewhere it breaks the line.
      if (node.nextSibling !== null) {
        end();
        open = { list, content: [] };
      }
      return;
    }
    const ref = node.getAttribute('data-ref');
    if (ref !== null) {
      current(list).content.push({
        kind: 'ref',
        ref,
        label: node.getAttribute('data-label') ?? '',
      });
      return;
    }
    if (node.tagName === 'UL' || node.tagName === 'OL') {
      end();
      for (const child of Array.from(node.childNodes)) walk(child, marks, true);
      end();
      return;
    }
    if (node.tagName === 'LI' || BLOCK_TAGS.has(node.tagName)) {
      begin(node.tagName === 'LI' ? true : list);
      const inner = marksFor(node, marks);
      for (const child of Array.from(node.childNodes))
        walk(child, inner, node.tagName === 'LI' || list);
      end();
      return;
    }
    const inner = marksFor(node, marks);
    for (const child of Array.from(node.childNodes)) walk(child, inner, list);
  };

  for (const child of Array.from(root.childNodes)) walk(child, {}, false);
  end();

  const blocks: TextBlock[] = [];
  for (const line of lines) {
    const last = blocks[blocks.length - 1];
    if (line.list) {
      if (last?.kind === 'bulletList') last.items.push(line.content);
      else blocks.push({ kind: 'bulletList', items: [line.content] });
    } else {
      blocks.push({ kind: 'paragraph', content: line.content });
    }
  }
  return blocks.length > 0 ? blocks : [{ kind: 'paragraph', content: [] }];
}

function inlineToNodes(content: readonly InlineNode[]): Node[] {
  const nodes: Node[] = [];
  for (const node of content) {
    if (node.kind === 'ref') {
      const chip = document.createElement('span');
      chip.setAttribute('data-ref', node.ref);
      chip.setAttribute('data-label', node.label);
      chip.setAttribute('contenteditable', 'false');
      chip.className = 'rounded-sm bg-sunken px-1 text-fg-2';
      chip.textContent = node.label !== '' ? node.label : node.ref;
      nodes.push(chip);
      continue;
    }
    let wrapped: Node = document.createTextNode(node.text);
    const marks = node.marks;
    if (marks?.strike === true) wrapped = wrap('s', wrapped);
    if (marks?.italic === true) wrapped = wrap('em', wrapped);
    if (marks?.bold === true) wrapped = wrap('strong', wrapped);
    if (marks?.link !== undefined) {
      const anchor = wrap('a', wrapped);
      anchor.setAttribute('href', marks.link);
      anchor.setAttribute('rel', 'noopener noreferrer');
      anchor.setAttribute('target', '_blank');
      wrapped = anchor;
    }
    nodes.push(wrapped);
  }
  return nodes;
}

function wrap(tag: string, child: Node): HTMLElement {
  const element = document.createElement(tag);
  element.append(child);
  return element;
}

function line(content: readonly InlineNode[], tag: 'div' | 'li'): HTMLElement {
  const element = document.createElement(tag);
  const nodes = inlineToNodes(content);
  if (nodes.length === 0) element.append(document.createElement('br'));
  else element.append(...nodes);
  return element;
}

/** Replaces the editor's content with the blocks (an empty line for none). */
export function blocksToDom(root: HTMLElement, blocks: readonly TextBlock[]): void {
  const children: HTMLElement[] = [];
  for (const block of blocks) {
    if (block.kind === 'paragraph') {
      children.push(line(block.content, 'div'));
    } else {
      const list = document.createElement('ul');
      for (const item of block.items) list.append(line(item, 'li'));
      children.push(list);
    }
  }
  if (children.length === 0) children.push(line([], 'div'));
  root.replaceChildren(...children);
}

// The characters of the text nodes before a point, which is what `Range#toString` counts.
function charsBefore(root: HTMLElement, node: Node, offset: number): number {
  const range = document.createRange();
  range.selectNodeContents(root);
  range.setEnd(node, offset);
  return range.toString().length;
}

/** The caret as a count of text characters from the editor's start; undefined if it is elsewhere. */
export function caretOffset(root: HTMLElement): number | undefined {
  const selection = window.getSelection();
  if (!selection || selection.rangeCount === 0) return undefined;
  const { anchorNode, anchorOffset } = selection;
  if (!anchorNode || !root.contains(anchorNode)) return undefined;
  return charsBefore(root, anchorNode, anchorOffset);
}

/** Puts the caret `offset` text characters from the editor's start (the end if there are fewer). */
export function placeCaret(root: HTMLElement, offset: number): void {
  const selection = window.getSelection();
  if (!selection) return;
  const walker = document.createTreeWalker(root, NodeFilter.SHOW_TEXT);
  let remaining = offset;
  let last: Text | null = null;
  for (let node = walker.nextNode(); node !== null; node = walker.nextNode()) {
    const text = node as Text;
    last = text;
    if (remaining <= text.length) {
      selection.collapse(text, remaining);
      return;
    }
    remaining -= text.length;
  }
  if (last) {
    selection.collapse(last, last.length);
    return;
  }
  selection.collapse(root, 0);
}
