import type { TokenizerExtension } from 'marked';

/**
 * Inline links and images, `[label](destination "title")`, replacing marked's `link` rule for the
 * dialect. marked's regex has two limits that matter for exact round trips: its label cannot hold
 * a code span that contains a backtick, and it un-escapes `\[` and `\]` in the label before the
 * label is parsed (so `\[x\](y)` turns into a nested link). This reads the label as written.
 * Reference links are still marked's.
 */

const PUNCTUATION = /[!-/:-@[-`{-~]/;

const unescape = (value: string): string => value.replace(/\\([!-/:-@[-`{-~])/g, '$1');

/** The index of the `]` that closes the `[` before `from`, skipping escapes and code spans. */
function labelEnd(src: string, from: number): number {
  let depth = 1;
  let i = from;
  while (i < src.length) {
    const ch = src[i] as string;
    if (ch === '\\') {
      i += 2;
    } else if (ch === '`') {
      let run = 1;
      while (src[i + run] === '`') run++;
      const matching = matchingRun(src, i + run, run);
      i = matching === -1 ? i + run : matching;
    } else if (ch === '[') {
      depth++;
      i++;
    } else if (ch === ']') {
      if (--depth === 0) return i;
      i++;
    } else {
      i++;
    }
  }
  return -1;
}

/** The index just after the next backtick run of exactly `run` backticks at or after `from`. */
function matchingRun(src: string, from: number, run: number): number {
  let j = from;
  while (j < src.length) {
    const at = src.indexOf('`', j);
    if (at === -1) return -1;
    let end = at;
    while (src[end] === '`') end++;
    if (end - at === run) return end;
    j = end;
  }
  return -1;
}

const SPACE = /[ \t]/;

interface Destination {
  href: string;
  title: string | null;
  end: number;
}

/** The destination and optional title after `](` at `from`, and the index after the `)`. */
function destination(src: string, from: number): Destination | null {
  let i = from;
  const skip = () => {
    let newlines = 0;
    while (i < src.length && (SPACE.test(src[i] as string) || src[i] === '\n')) {
      if (src[i] === '\n' && ++newlines > 1) return;
      i++;
    }
  };
  skip();
  let href: string;
  if (src[i] === '<') {
    let j = i + 1;
    while (j < src.length && src[j] !== '>') {
      if (src[j] === '\n' || src[j] === '<') return null;
      j += src[j] === '\\' ? 2 : 1;
    }
    if (src[j] !== '>') return null;
    href = unescape(src.slice(i + 1, j));
    i = j + 1;
  } else {
    let depth = 0;
    let j = i;
    while (j < src.length) {
      const ch = src[j] as string;
      // eslint-disable-next-line no-control-regex
      if (/[\s\u0000-\u001f\u007f]/.test(ch)) break;
      if (ch === '\\' && PUNCTUATION.test(src[j + 1] ?? '')) {
        j += 2;
        continue;
      }
      if (ch === '(') depth++;
      else if (ch === ')') {
        if (depth === 0) break;
        depth--;
      }
      j++;
    }
    if (depth !== 0) return null;
    href = unescape(src.slice(i, j));
    i = j;
  }
  const beforeTitle = i;
  skip();
  let title: string | null = null;
  const opener = src[i];
  if (i > beforeTitle && (opener === '"' || opener === "'" || opener === '(')) {
    const closer = opener === '(' ? ')' : opener;
    let j = i + 1;
    while (j < src.length && src[j] !== closer) j += src[j] === '\\' ? 2 : 1;
    if (src[j] !== closer) return null;
    title = unescape(src.slice(i + 1, j));
    i = j + 1;
    skip();
  }
  return src[i] === ')' ? { href, title, end: i + 1 } : null;
}

export const linkTokenizer: TokenizerExtension = {
  name: 'inlineLink',
  level: 'inline',
  tokenizer(src) {
    const image = src.startsWith('![');
    if (!image && !src.startsWith('[')) return undefined;
    if (!image && this.lexer.state.inLink) return undefined;
    const open = image ? 2 : 1;
    const close = labelEnd(src, open);
    if (close === -1 || src[close + 1] !== '(') return undefined;
    const dest = destination(src, close + 2);
    if (dest === null) return undefined;
    const label = src.slice(open, close);
    const wasInLink = this.lexer.state.inLink;
    this.lexer.state.inLink = true;
    const tokens = this.lexer.inlineTokens(label);
    this.lexer.state.inLink = wasInLink;
    return {
      type: image ? 'image' : 'link',
      raw: src.slice(0, dest.end),
      href: dest.href,
      title: dest.title,
      text: label,
      tokens,
    };
  },
};
