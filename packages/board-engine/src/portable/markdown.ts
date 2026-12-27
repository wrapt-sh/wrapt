import type * as Y from 'yjs';
import { getRichText, setRichText } from '../model/text.ts';
import type { InlineNode, TextBlock, TextMarks } from '../model/text.ts';

/**
 * The Markdown subset of the portable board JSON: `**bold**`, `*italic*`, `~~strike~~`,
 * `[label](url)`, `- ` bullet lists and `[[REF]]` entity chips. One line is one paragraph (or one
 * list item), matching the plain-text model of the item text; a backslash escapes `\ * ~ [ ] ( ) -`.
 * Parsing is lenient: markers toggle, an unclosed marker formats the rest of the line.
 */

const ESCAPABLE = '\\*~[]()-';

interface Active {
  bold: boolean;
  italic: boolean;
  strike: boolean;
  link: string | undefined;
}

function escapeText(text: string): string {
  let out = '';
  for (const ch of text) {
    if (ch === '\n' || ch === '\r') out += ' ';
    else if (ch === '\\' || ch === '*' || ch === '~' || ch === '[' || ch === ']') out += `\\${ch}`;
    else out += ch;
  }
  return out;
}

function escapeUrl(url: string): string {
  let out = '';
  for (const ch of url) {
    if (ch === '\\' || ch === '(' || ch === ')') out += `\\${ch}`;
    else if (ch === '\n' || ch === '\r' || ch === ' ') out += encodeURIComponent(ch);
    else out += ch;
  }
  return out;
}

function activeOf(marks: TextMarks | undefined): Active {
  return {
    bold: marks?.bold === true,
    italic: marks?.italic === true,
    strike: marks?.strike === true,
    link: marks?.link,
  };
}

const NONE: Active = { bold: false, italic: false, strike: false, link: undefined };

function transition(from: Active, to: Active): string {
  let out = '';
  if (from.link !== to.link) {
    // Close every mark and the link, then open the new link on clean ground.
    out += transition(from, { ...NONE, link: from.link });
    if (from.link !== undefined) out += `](${escapeUrl(from.link)})`;
    if (to.link !== undefined) out += '[';
    return out + transition({ ...NONE, link: to.link }, to);
  }
  if (from.bold !== to.bold) out += '**';
  if (from.italic !== to.italic) out += '*';
  if (from.strike !== to.strike) out += '~~';
  return out;
}

function chipText(node: Extract<InlineNode, { kind: 'ref' }>): string | undefined {
  const refOk = node.ref !== '' && !/[[\]\n\r]/.test(node.ref);
  return refOk ? `[[${node.ref}]]` : undefined;
}

export function inlineToMarkdown(nodes: readonly InlineNode[]): string {
  let out = '';
  let current: Active = NONE;
  for (const node of nodes) {
    if (node.kind === 'text') {
      if (node.text === '') continue;
      const next = activeOf(node.marks);
      out += transition(current, next) + escapeText(node.text);
      current = next;
    } else {
      out += transition(current, NONE);
      current = NONE;
      out += chipText(node) ?? escapeText(node.label !== '' ? node.label : node.ref);
    }
  }
  return out + transition(current, NONE);
}

/** Markdown of the blocks: paragraphs and list items are lines joined by newlines. */
export function blocksToMarkdown(blocks: readonly TextBlock[]): string {
  const lines: string[] = [];
  for (const block of blocks) {
    if (block.kind === 'paragraph') {
      const line = inlineToMarkdown(block.content);
      lines.push(line === '-' || line.startsWith('- ') ? `\\${line}` : line);
    } else {
      for (const item of block.items) lines.push(`- ${inlineToMarkdown(item)}`);
    }
  }
  return lines.join('\n');
}

function marksOf(active: Active): TextMarks | undefined {
  const marks: TextMarks = {};
  if (active.bold) marks.bold = true;
  if (active.italic) marks.italic = true;
  if (active.strike) marks.strike = true;
  if (active.link !== undefined) marks.link = active.link;
  return Object.keys(marks).length > 0 ? marks : undefined;
}

function sameMarks(a: TextMarks | undefined, b: TextMarks | undefined): boolean {
  return (
    a?.bold === b?.bold && a?.italic === b?.italic && a?.strike === b?.strike && a?.link === b?.link
  );
}

function mergeText(nodes: readonly InlineNode[]): InlineNode[] {
  const out: InlineNode[] = [];
  for (const node of nodes) {
    const last = out[out.length - 1];
    if (last?.kind === 'text' && node.kind === 'text' && sameMarks(last.marks, node.marks)) {
      out[out.length - 1] = last.marks
        ? { kind: 'text', text: last.text + node.text, marks: last.marks }
        : { kind: 'text', text: last.text + node.text };
    } else {
      out.push(node);
    }
  }
  return out;
}

interface LinkParse {
  label: string;
  url: string;
  end: number;
}

// Reads `[label](url)` at `start` (which holds `[`); end is the index after the closing paren.
function parseLink(src: string, start: number): LinkParse | undefined {
  let j = start + 1;
  while (j < src.length && src.charAt(j) !== ']') {
    if (src.charAt(j) === '\\' && j + 1 < src.length) j += 1;
    j += 1;
  }
  if (j >= src.length || src.charAt(j + 1) !== '(') return undefined;
  let url = '';
  let k = j + 2;
  while (k < src.length && src.charAt(k) !== ')') {
    const ch = src.charAt(k);
    if (ch === '\\' && k + 1 < src.length && ESCAPABLE.includes(src.charAt(k + 1))) {
      url += src.charAt(k + 1);
      k += 2;
    } else {
      url += ch;
      k += 1;
    }
  }
  if (k >= src.length || url === '') return undefined;
  return { label: src.slice(start + 1, j), url, end: k + 1 };
}

function parseInline(src: string, base: Active): InlineNode[] {
  const out: InlineNode[] = [];
  let { bold, italic, strike } = base;
  const { link } = base;
  let buf = '';
  const flush = (): void => {
    if (buf === '') return;
    const marks = marksOf({ bold, italic, strike, link });
    out.push(marks ? { kind: 'text', text: buf, marks } : { kind: 'text', text: buf });
    buf = '';
  };
  let i = 0;
  while (i < src.length) {
    const ch = src.charAt(i);
    if (ch === '\\' && i + 1 < src.length && ESCAPABLE.includes(src.charAt(i + 1))) {
      buf += src.charAt(i + 1);
      i += 2;
    } else if (src.startsWith('**', i)) {
      flush();
      bold = !bold;
      i += 2;
    } else if (ch === '*') {
      flush();
      italic = !italic;
      i += 1;
    } else if (src.startsWith('~~', i)) {
      flush();
      strike = !strike;
      i += 2;
    } else if (src.startsWith('[[', i) && src.indexOf(']]', i + 2) > i + 2) {
      const end = src.indexOf(']]', i + 2);
      const ref = src.slice(i + 2, end);
      if (/[[\]\n]/.test(ref)) {
        buf += ch;
        i += 1;
      } else {
        flush();
        out.push({ kind: 'ref', ref, label: ref });
        i = end + 2;
      }
    } else if (ch === '[' && link === undefined) {
      const parsed = parseLink(src, i);
      if (parsed) {
        flush();
        out.push(...parseInline(parsed.label, { bold, italic, strike, link: parsed.url }));
        i = parsed.end;
      } else {
        buf += ch;
        i += 1;
      }
    } else {
      buf += ch;
      i += 1;
    }
  }
  flush();
  return mergeText(out);
}

/** Parses the Markdown subset into text blocks. The empty string gives no blocks. */
export function markdownToBlocks(markdown: string): TextBlock[] {
  if (markdown === '') return [];
  const blocks: TextBlock[] = [];
  for (const line of markdown.replace(/\r\n?/g, '\n').split('\n')) {
    if (line === '-' || line.startsWith('- ')) {
      const item = parseInline(line.slice(2), NONE);
      const last = blocks[blocks.length - 1];
      if (last?.kind === 'bulletList') last.items.push(item);
      else blocks.push({ kind: 'bulletList', items: [item] });
    } else {
      blocks.push({ kind: 'paragraph', content: parseInline(line, NONE) });
    }
  }
  return blocks;
}

/** Markdown of an item's `tx` fragment. */
export function fragmentToMarkdown(fragment: Y.XmlFragment): string {
  return blocksToMarkdown(getRichText(fragment));
}

/** Replaces the fragment's content with the parsed Markdown (the fragment must be in a doc). */
export function setFragmentFromMarkdown(fragment: Y.XmlFragment, markdown: string): void {
  setRichText(fragment, markdownToBlocks(markdown));
}
