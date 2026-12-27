import { isWordChar, matchMention } from './mention-grammar.ts';

/**
 * Escaping of text outside code (plan 4.3 "Escaping"): a backslash goes exactly where a character
 * would otherwise change the parse. Unmarked text must come back as the same unmarked text.
 */

export interface EscapeContext {
  /** Inside a table cell: `|` is escaped and line-start rules do not apply. */
  cell: boolean;
  /** Nothing has been written on this line yet (after the container prefix or a hard break). */
  lineStart: boolean;
  /** The character before this text in the source, when the previous node shares its marks. */
  prev: string;
  /** An inline node (other than a hard break) comes before this text on its line. */
  hasPrev: boolean;
  /** Another inline node follows this text. */
  hasNext: boolean;
}

const ENTITY = /^&(?:#[0-9]+|#[xX][0-9a-fA-F]+|[A-Za-z][A-Za-z0-9]*);/;
const alnum = (ch: string | undefined): boolean => ch !== undefined && /[\p{L}\p{N}]/u.test(ch);

export function escapeText(text: string, ctx: EscapeContext): string {
  const n = text.length;
  let out = '';
  for (let i = 0; i < n; i++) {
    const ch = text[i] as string;
    const prev = i > 0 ? (text[i - 1] as string) : ctx.prev;
    const next = i + 1 < n ? (text[i + 1] as string) : undefined;
    const atNodeEnd = i === n - 1;
    let escape = false;
    switch (ch) {
      case '\\':
      case '`':
      case '*':
      case '[':
      case ']':
      case '~':
        escape = true;
        break;
      case '_':
        escape = !(i > 0 && alnum(text[i - 1]) && alnum(next));
        break;
      case '=':
        escape = next === '=' || prev === '=' || i === 0 || atNodeEnd;
        break;
      case '|':
        escape = ctx.cell || (ctx.lineStart && i === 0);
        break;
      case '<':
        escape = next === undefined ? ctx.hasNext : /[A-Za-z/!?]/.test(next);
        break;
      case '&':
        escape = ENTITY.test(text.slice(i));
        break;
      case '!':
        escape = next === undefined ? ctx.hasNext : next === '[';
        break;
      case '@':
        escape = (prev !== '' && isWordChar(prev)) || matchMention(text, i, prev) !== null;
        break;
      case ':':
        escape = text.startsWith('//', i + 1) && /(?:ftp|https?)$/i.test(text.slice(0, i));
        break;
      case '.':
        escape = text.slice(Math.max(0, i - 3), i) === 'www';
        break;
      default:
        break;
    }
    if (!escape && ctx.lineStart && !ctx.cell && i === 0) escape = escapesAtLineStart(text, ctx);
    if (!escape && !ctx.cell && ctx.lineStart) escape = digitMarker(text, i);
    out += escape ? `\\${ch}` : ch;
  }
  return out;
}

/**
 * The first character of a line, when it would start a block: a heading, quote, list item,
 * thematic break, setext underline, or the delimiter row of a table (`--- | ---`, or just `-:`,
 * since a GFM table needs no pipes).
 */
function escapesAtLineStart(text: string, ctx: EscapeContext): boolean {
  const ch = text[0] as string;
  const rest = text.slice(1);
  const lineEnds = !ctx.hasNext;
  const delimiterRow = /^:?-+:?[ \t]*(?:\||$)/.exec(text);
  const isDelimiterRow = delimiterRow !== null && (delimiterRow[0].endsWith('|') || lineEnds);
  switch (ch) {
    case '#':
    case '>':
      return true;
    case '+':
    case '-':
      if (rest === '' ? lineEnds : /^[ \t]/.test(rest)) return true;
      return (/^-*[ \t]*$/.test(rest) && lineEnds) || isDelimiterRow;
    case '=':
      return /^=*[ \t]*$/.test(rest) && lineEnds;
    case ':':
      return isDelimiterRow;
    default:
      return false;
  }
}

/** `1.` or `1)` at the start of a line followed by a space or the end: escape the delimiter. */
function digitMarker(text: string, i: number): boolean {
  const m = /^\d{1,9}([.)])(?:[ \t]|$)/.exec(text);
  return m !== null && i === m[0].indexOf(m[1] as string);
}

/** Text inside `<summary>`: plain HTML text, not Markdown. */
export function escapeHtml(text: string): string {
  return text.replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;');
}
