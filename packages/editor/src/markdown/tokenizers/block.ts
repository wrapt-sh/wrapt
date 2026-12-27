import type { TokenizerExtension } from 'marked';

/** Block tokenizers: `<details>` blocks and `<!-- id:… -->` marker lines. */

const DETAILS_OPEN = /^ {0,3}<details(?:[ \t][^>\n]*)?>[ \t]*$/;
const DETAILS_CLOSE = /^ {0,3}<\/details>[ \t]*$/;
const SUMMARY = /^ {0,3}<summary>(.*)<\/summary>[ \t]*$/;
// a backtick fence's info string holds no backtick (otherwise the line is a code span)
const FENCE = /^ {0,3}(`{3,}(?=[^`]*$)|~{3,})/;

/** The inverse of the serializer's `escapeHtml` (plus the two other common quote entities). */
export function unescapeHtml(text: string): string {
  return text.replace(/&(amp|lt|gt|quot|#39);/g, (_m, name: string) => {
    switch (name) {
      case 'amp':
        return '&';
      case 'lt':
        return '<';
      case 'gt':
        return '>';
      case 'quot':
        return '"';
      default:
        return "'";
    }
  });
}

/**
 * The lines of `src` up to the `</details>` that closes the opening line, nesting counted and
 * fenced code skipped; null when there is none.
 */
function findDetailsEnd(lines: string[]): number | null {
  let depth = 1;
  let fence: string | null = null;
  for (let i = 1; i < lines.length; i++) {
    const line = lines[i] as string;
    if (fence !== null) {
      const close = new RegExp(
        `^ {0,3}${fence[0] === '`' ? '`' : '~'}{${String(fence.length)},}[ \\t]*$`,
      );
      if (close.test(line)) fence = null;
      continue;
    }
    const opening = FENCE.exec(line);
    if (opening !== null) {
      fence = opening[1] as string;
      continue;
    }
    if (DETAILS_OPEN.test(line)) depth++;
    else if (DETAILS_CLOSE.test(line) && --depth === 0) return i;
  }
  return null;
}

export const detailsTokenizer: TokenizerExtension = {
  name: 'details',
  level: 'block',
  start: (src) => {
    const m = /\n {0,3}<details[\s>]/.exec(src);
    return m === null ? undefined : m.index;
  },
  tokenizer(src) {
    const lines = src.split('\n');
    if (!DETAILS_OPEN.test(lines[0] as string)) return undefined;
    const end = findDetailsEnd(lines);
    if (end === null) return undefined;
    const raw = lines.slice(0, end + 1).join('\n') + (end + 1 < lines.length ? '\n' : '');
    const inner = lines.slice(1, end);
    let summary = '';
    const first = inner.findIndex((l) => l.trim() !== '');
    if (first !== -1) {
      const m = SUMMARY.exec(inner[first] as string);
      if (m !== null) {
        summary = unescapeHtml(m[1] as string);
        inner.splice(first, 1);
      }
    }
    const body = inner
      .join('\n')
      .replace(/^\s*\n/, '')
      .trimEnd();
    const top = this.lexer.state.top;
    this.lexer.state.top = true;
    const tokens = this.lexer.blockTokens(body === '' ? '' : `${body}\n`, []);
    this.lexer.state.top = top;
    return { type: 'details', raw, summary, tokens };
  },
};

const ID_LINE = /^ {0,3}<!--[ \t]*id:[A-Za-z0-9_-]{1,64}[ \t]*-->[ \t]*(?:\n|$)/;

export const blockIdMarkerTokenizer: TokenizerExtension = {
  name: 'idMarkerLine',
  level: 'block',
  start: (src) => {
    const m = /\n {0,3}<!--[ \t]*id:/.exec(src);
    return m === null ? undefined : m.index;
  },
  tokenizer(src) {
    const m = ID_LINE.exec(src);
    return m === null ? undefined : { type: 'idMarker', raw: m[0] };
  },
};
