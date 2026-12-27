import { canonicalizeDoc } from './canonicalize.ts';
import { escapeHtml, escapeText } from './escape.ts';
import { ALERT_OF_VARIANT, str, type DocMark, type DocNode } from './types.ts';

/**
 * Wrapt Markdown from a ProseMirror JSON document (plan 4.3 "Serialize"): `canonicalizeDoc`
 * first, then the canonical form. Deterministic: the same document always gives the same string,
 * whatever its block ids.
 */

const attr = (node: DocNode, key: string): unknown => node.attrs?.[key];

// ---------------------------------------------------------------- inline

const EMAIL =
  /^[a-zA-Z0-9.!#$%&'*+/=?^_`{|}~-]+@[a-zA-Z0-9](?:[a-zA-Z0-9-]{0,61}[a-zA-Z0-9])?(?:\.[a-zA-Z0-9](?:[a-zA-Z0-9-]{0,61}[a-zA-Z0-9])?)+$/;
// eslint-disable-next-line no-control-regex
const ABSOLUTE_URL = /^https?:\/\/[^\s\u0000-\u001f<>]+$/i;

/** The text between `<` and `>` when `<…>` reads back as exactly this link (plan D5), else null. */
function autolinkBody(href: string, text: string, cell: boolean): string | null {
  // an autolink has no backslash escapes, and in a cell the splitter reads `\|` as an escaped
  // pipe: a backslash before a pipe cannot be written, so the link takes the `[text](<dest>)` form
  if (cell && /\\\|/.test(href)) return null;
  if (ABSOLUTE_URL.test(href)) return text === href ? href : null;
  if (href.startsWith('mailto:')) {
    const address = href.slice('mailto:'.length);
    if (EMAIL.test(address) && text === address) return address;
    // a scheme autolink: `<mailto:maya@wrapt.example>` keeps the whole href as its text
    if (text === href && EMAIL.test(address)) return href;
  }
  return null;
}

/** `(dest)` for `[text](dest)`: `<…>` when it holds spaces, controls, brackets or unbalanced parens. */
function destination(href: string, cell: boolean): string {
  const pipes = (value: string) => (cell ? value.replace(/\|/g, '\\|') : value);
  let depth = 0;
  let balanced = true;
  for (const ch of href) {
    if (ch === '(') depth++;
    else if (ch === ')' && --depth < 0) balanced = false;
  }
  // eslint-disable-next-line no-control-regex
  if (href === '' || !balanced || depth !== 0 || /[\s\u0000-\u001f<>\\]/.test(href)) {
    return `<${pipes(href.replace(/[\\<>]/g, (c) => `\\${c}`))}>`;
  }
  return pipes(href);
}

const DELIMITERS: Record<string, [string, string]> = {
  bold: ['**', '**'],
  italic: ['*', '*'],
  underline: ['<u>', '</u>'],
  strike: ['~~', '~~'],
  highlight: ['==', '=='],
};

function codeSpan(text: string, cell: boolean): string {
  const body = cell ? text.replace(/\|/g, '\\|') : text;
  let longest = 0;
  for (const run of text.match(/`+/g) ?? []) longest = Math.max(longest, run.length);
  const ticks = '`'.repeat(longest + 1);
  // a closing backtick right after a backslash would read as an escaped backtick when marked masks
  // escapes before it looks for emphasis, so such a span is padded too
  const pad =
    text.startsWith('`') ||
    text.endsWith('`') ||
    text.endsWith('\\') ||
    (text.startsWith(' ') && text.endsWith(' ') && /[^ ]/.test(text));
  return pad ? `${ticks} ${body} ${ticks}` : `${ticks}${body}${ticks}`;
}

/**
 * Nesting in the Markdown output. The parser sorts marks by schema rank, so the nesting chosen
 * here changes the text, never the document. Two rules decide it:
 *  - `underline`, `highlight` and `link` (whose delimiters are not CommonMark emphasis) sit outside
 *    `bold`, `italic` and `strike`: a `**` that touches the text (`<u>**x**</u>`) is a valid
 *    emphasis delimiter, while one separated from it by punctuation (`**<u>x</u>**y`) is not;
 *  - the mark that lasts longest is outermost. Where two runs overlap without nesting (bold,
 *    then bold and italic, then italic) the earlier one is closed and the spans reopened in this
 *    order (`**a**` `*` `**b**` `c*`), which is the nesting CommonMark reads back.
 */
const OUTER = new Set(['link', 'underline', 'highlight']);
const NESTING = ['link', 'underline', 'highlight', 'bold', 'italic', 'strike'];
const nestingRank = (m: DocMark): number => NESTING.indexOf(m.type);

const sameMark = (a: DocMark, b: DocMark): boolean =>
  a.type === b.type && (a.type !== 'link' || a.attrs?.['href'] === b.attrs?.['href']);

/** The logical text of a node, for the character before the next one. */
function lastChar(node: DocNode | undefined): string {
  if (node === undefined) return '';
  if (node.type === 'text') return Array.from(node.text ?? '').at(-1) ?? '';
  if (node.type === 'mention') return String(attr(node, 'handle')).slice(-1);
  if (node.type === 'entityRef') return ']';
  return '';
}

const keyOf = (node: DocNode | undefined): string =>
  (node?.marks ?? []).map((m) => `${m.type}:${str(m.attrs?.['href'])}`).join('|');

function chip(node: DocNode, cell: boolean): string {
  const label = attr(node, 'label');
  const body =
    typeof label === 'string' ? `${String(attr(node, 'ref'))}|${label}` : String(attr(node, 'ref'));
  return `[[${cell ? body.replace(/\|/g, '\\|') : body}]]`;
}

/** The inline content of one text block as Markdown (hard breaks produce line breaks). */
function inlineToString(nodes: DocNode[] | undefined, cell: boolean): string {
  const list = nodes ?? [];
  const stack: DocMark[] = [];
  let out = '';
  let lineStart = true;
  const emit = (value: string) => {
    if (value !== '') {
      out += value;
      lineStart = false;
    }
  };
  const close = (to: number) => {
    while (stack.length > to) {
      const mark = stack.pop() as DocMark;
      emit(
        mark.type === 'link'
          ? `](${destination(String(mark.attrs?.['href']), cell)})`
          : (DELIMITERS[mark.type] as [string, string])[1],
      );
    }
  };
  /** The last node index of the run of `mark` that covers node `i`. */
  const runEnd = (i: number, mark: DocMark): number => {
    let end = i;
    while (end + 1 < list.length && (list[end + 1]?.marks ?? []).some((m) => sameMark(m, mark))) {
      end++;
    }
    return end;
  };
  list.forEach((node, i) => {
    if (node.type === 'hardBreak') {
      close(0);
      out += cell ? '<br>' : '\\\n';
      lineStart = true;
      return;
    }
    const target = (node.marks ?? [])
      .filter((m) => m.type !== 'code')
      .sort(
        (x, y) =>
          Number(OUTER.has(y.type)) - Number(OUTER.has(x.type)) ||
          runEnd(i, y) - runEnd(i, x) ||
          nestingRank(x) - nestingRank(y),
      );
    let keep = 0;
    while (
      keep < stack.length &&
      keep < target.length &&
      sameMark(stack[keep] as DocMark, target[keep] as DocMark)
    ) {
      keep++;
    }
    close(keep);
    const open = target.slice(keep);
    let autolinked = false;
    for (let k = 0; k < open.length; k++) {
      const mark = open[k] as DocMark;
      if (mark.type === 'link') {
        const href = String(mark.attrs?.['href']);
        const next = list[i + 1];
        const alone =
          stack.length === 0 &&
          open.length === 1 &&
          target.length === 1 &&
          node.type === 'text' &&
          !(node.marks ?? []).some((m) => m.type === 'code') &&
          !(next?.marks ?? []).some((m) => sameMark(m, mark));
        const body =
          alone && node.type === 'text' ? autolinkBody(href, node.text ?? '', cell) : null;
        if (body !== null) {
          emit(`<${cell ? body.replace(/\|/g, '\\|') : body}>`);
          autolinked = true;
          break;
        }
        emit('[');
      } else {
        emit((DELIMITERS[mark.type] as [string, string])[0]);
      }
      stack.push(mark);
    }
    if (autolinked) return;
    if (node.type === 'text') {
      if ((node.marks ?? []).some((m) => m.type === 'code')) {
        emit(codeSpan(node.text ?? '', cell));
      } else {
        const prev = list[i - 1];
        emit(
          escapeText(node.text ?? '', {
            cell,
            lineStart,
            prev: prev !== undefined && keyOf(prev) === keyOf(node) ? lastChar(prev) : '',
            hasPrev: i > 0 && prev?.type !== 'hardBreak',
            hasNext: i + 1 < list.length,
          }),
        );
      }
    } else if (node.type === 'entityRef') {
      emit(chip(node, cell));
    } else if (node.type === 'mention') {
      emit(`@${String(attr(node, 'handle'))}`);
    }
  });
  close(0);
  return out;
}

// ---------------------------------------------------------------- blocks

const prefixLines = (lines: string[], first: string, rest: string): string[] =>
  lines.map((l, i) => (l === '' ? (i === 0 ? first.trimEnd() : '') : (i === 0 ? first : rest) + l));

/** Blocks separated by one blank line. */
function blocksToLines(blocks: DocNode[] | undefined): string[] {
  const lines: string[] = [];
  (blocks ?? []).forEach((block, i) => {
    if (i > 0) lines.push('');
    lines.push(...blockToLines(block));
  });
  return lines;
}

function fence(text: string, language: string | null): string[] {
  let longest = 0;
  for (const run of text.match(/`+/g) ?? []) longest = Math.max(longest, run.length);
  const ticks = '`'.repeat(Math.max(3, longest + 1));
  return [`${ticks}${language ?? ''}`, ...(text === '' ? [] : text.split('\n')), ticks];
}

/**
 * One list item. `marker` starts the first line, `width` is the content column that later lines
 * are indented to. An item whose first paragraph is empty is written as its bare marker; any other
 * blocks follow on the next lines (after a blank line for a task item, so that `[ ]` stays a
 * paragraph of its own).
 */
function itemLines(item: DocNode, marker: string, width: number, bare: string): string[] {
  let blocks = item.content ?? [];
  const first = blocks[0];
  const emptyFirst = first?.type === 'paragraph' && (first.content ?? []).length === 0;
  if (emptyFirst) blocks = blocks.slice(1);
  if (blocks.length === 0) return [bare];
  const lines = blocksToLines(blocks);
  const indent = ' '.repeat(width);
  if (emptyFirst) {
    const task = marker.startsWith('- [');
    return [bare, ...(task ? [''] : []), ...lines.map((l) => (l === '' ? '' : indent + l))];
  }
  return prefixLines(lines, marker, indent);
}

function listToLines(list: DocNode): string[] {
  const items = list.content ?? [];
  const loose = items.some((item) => (item.content ?? []).length > 1);
  const out: string[] = [];
  const start = list.type === 'orderedList' ? Number(attr(list, 'start') ?? 1) : 0;
  items.forEach((item, i) => {
    if (i > 0 && loose) out.push('');
    if (list.type === 'orderedList') {
      const n = String(start + i);
      out.push(...itemLines(item, `${n}. `, n.length + 2, `${n}.`));
    } else if (list.type === 'taskList') {
      const box = attr(item, 'checked') === true ? '[x]' : '[ ]';
      out.push(...itemLines(item, `- ${box} `, 2, `- ${box}`));
    } else {
      out.push(...itemLines(item, '- ', 2, '-'));
    }
  });
  return out;
}

function alignDelimiter(align: unknown): string {
  switch (align) {
    case 'left':
      return ':---';
    case 'center':
      return ':---:';
    case 'right':
      return '---:';
    default:
      return '---';
  }
}

function tableToLines(table: DocNode): string[] {
  const rows = table.content ?? [];
  const row = (cells: string[]) => `|${cells.map((c) => (c === '' ? ' ' : ` ${c} `)).join('|')}|`;
  const text = (r: DocNode) =>
    (r.content ?? []).map((cell) => inlineToString(cell.content?.[0]?.content, true));
  const head = rows[0] as DocNode;
  return [
    row(text(head)),
    row((head.content ?? []).map((c) => alignDelimiter(attr(c, 'align')))),
    ...rows.slice(1).map((r) => row(text(r))),
  ];
}

function blockToLines(node: DocNode): string[] {
  switch (node.type) {
    case 'paragraph':
      return inlineToString(node.content, false).split('\n');
    case 'heading': {
      const level = Number(attr(node, 'level') ?? 1);
      // a trailing run of `#` after a space would be read as the optional closing sequence
      const text = inlineToString(node.content, false).replace(/(^|[ \t])(#+)$/, '$1\\$2');
      return [text === '' ? '#'.repeat(level) : `${'#'.repeat(level)} ${text}`];
    }
    case 'horizontalRule':
      return ['---'];
    case 'codeBlock': {
      const text = (node.content ?? []).map((n) => n.text ?? '').join('');
      const language = attr(node, 'language');
      return fence(text, typeof language === 'string' ? language : null);
    }
    case 'blockquote':
      return prefixLines(blocksToLines(node.content), '> ', '> ').map((l) => (l === '' ? '>' : l));
    case 'callout': {
      const variant = str(attr(node, 'variant'), 'info');
      const body = blocksToLines(node.content);
      const gap = node.content?.[0]?.type === 'paragraph' ? [] : [''];
      return prefixLines(
        [`[!${ALERT_OF_VARIANT[variant] ?? 'NOTE'}]`, ...gap, ...body],
        '> ',
        '> ',
      ).map((l) => (l === '' ? '>' : l));
    }
    case 'bulletList':
    case 'orderedList':
    case 'taskList':
      return listToLines(node);
    case 'table':
      return tableToLines(node);
    case 'details': {
      const summary = (node.content?.[0]?.content ?? []).map((n) => n.text ?? '').join('');
      return [
        '<details>',
        `<summary>${escapeHtml(summary)}</summary>`,
        '',
        ...blocksToLines(node.content?.[1]?.content),
        '',
        '</details>',
      ];
    }
    case 'entityCard':
      return fence(String(attr(node, 'ref')), 'harness-embed');
    case 'childPage':
      return fence(String(attr(node, 'note_id')), 'harness-subpage');
    case 'harnessImage': {
      const alt = attr(node, 'alt');
      const caption = attr(node, 'caption');
      const label =
        typeof alt === 'string'
          ? escapeText(alt, {
              cell: false,
              lineStart: false,
              prev: '',
              hasPrev: false,
              hasNext: false,
            })
          : '';
      const title =
        typeof caption === 'string' ? ` "${caption.replace(/[\\"]/g, (c) => `\\${c}`)}"` : '';
      return [`![${label}](harness-file:${String(attr(node, 'file_id'))}${title})`];
    }
    case 'harnessFile': {
      const name = escapeText(str(attr(node, 'name')), {
        cell: false,
        lineStart: false,
        prev: '',
        hasPrev: false,
        hasNext: false,
      });
      return [`[${name}](harness-file:${String(attr(node, 'file_id'))})`];
    }
    default:
      return [];
  }
}

/** Serializes a document to Wrapt Markdown (canonicalized first). */
export function serializeMarkdown(doc: DocNode): string {
  const lines = blocksToLines(canonicalizeDoc(doc).content);
  const text = lines.join('\n');
  return text.trim() === '' ? '' : `${text}\n`;
}
