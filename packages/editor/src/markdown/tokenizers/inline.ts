import { formatRef, parseTextRef } from '@wrapt/api-client/refs';
import type { TokenizerExtension } from 'marked';
import { isWordChar, matchMention } from '../mention-grammar.ts';
import { findClosing } from './scan.ts';

/** Inline tokenizers for the dialect's own syntax: `[[ref|label]]`, `@handle`, `<u>`, `==`, `<br>`. */

type Tokens = { raw: string }[];

/**
 * The chip at the start of `src`: `[[T-205]]` and `[[T-205|label]]`, whatever `parseTextRef`
 * (ADR-0008) accepts. The tokenizer below and the editor's input rule share it (typed = parsed).
 */
export function matchEntityRef(
  src: string,
): { raw: string; ref: string; label: string | null } | undefined {
  if (!src.startsWith('[[')) return undefined;
  const close = src.indexOf(']]', 2);
  if (close === -1) return undefined;
  const raw = src.slice(0, close + 2);
  const parsed = parseTextRef(raw);
  if (!parsed.ok) return undefined;
  return { raw, ref: formatRef(parsed.value.ref), label: parsed.value.label ?? null };
}

/** `[[T-205]]` and `[[T-205|label]]`. */
export const entityRefTokenizer: TokenizerExtension = {
  name: 'entityRef',
  level: 'inline',
  start: (src) => {
    const at = src.indexOf('[[');
    return at === -1 ? undefined : at;
  },
  tokenizer(src) {
    const found = matchEntityRef(src);
    return found === undefined ? undefined : { type: 'entityRef', ...found };
  },
};

/** `@maya`: the mentions.rs grammar. The preceding character comes from the tokens so far. */
export const mentionTokenizer: TokenizerExtension = {
  name: 'mention',
  level: 'inline',
  // Only a `@` that does not follow a word character can start a mention. A `@` after one (an
  // e-mail address) must not cut the text there, or the GFM e-mail autolink never sees its start.
  start: (src) => {
    for (let at = src.indexOf('@'); at !== -1; at = src.indexOf('@', at + 1)) {
      if (at === 0 || !isWordChar(src[at - 1] as string)) return at;
    }
    return undefined;
  },
  tokenizer(src, tokens) {
    if (!src.startsWith('@')) return undefined;
    const last = (tokens as unknown as Tokens).at(-1);
    const prev = last === undefined ? '' : (Array.from(last.raw).at(-1) ?? '');
    const handle = matchMention(src, 0, prev);
    if (handle === null) return undefined;
    return { type: 'mention', raw: `@${handle}`, handle };
  },
};

/** `<u>text</u>`: the inner text is inline Markdown. */
export const underlineTokenizer: TokenizerExtension = {
  name: 'underline',
  level: 'inline',
  start: (src) => {
    const at = src.indexOf('<u>');
    return at === -1 ? undefined : at;
  },
  tokenizer(src) {
    if (!src.startsWith('<u>')) return undefined;
    const close = findClosing(src, 3, '</u>');
    if (close <= 3) return undefined;
    const inner = src.slice(3, close);
    return {
      type: 'underline',
      raw: src.slice(0, close + 4),
      text: inner,
      tokens: this.lexer.inlineTokens(inner),
    };
  },
};

/** `==text==` (TipTap Highlight's syntax). */
export const highlightTokenizer: TokenizerExtension = {
  name: 'highlight',
  level: 'inline',
  start: (src) => {
    const at = src.indexOf('==');
    return at === -1 ? undefined : at;
  },
  tokenizer(src) {
    if (!src.startsWith('==')) return undefined;
    if (/^==[\s=]/.test(src) || src.length < 5) return undefined;
    let from = 2;
    for (;;) {
      const close = findClosing(src, from, '==');
      if (close === -1) return undefined;
      const before = src[close - 1] as string;
      const after = src[close + 2];
      // the closer must follow a non-space and must not be part of a longer run of `=`
      if (!/\s/.test(before) && before !== '=' && after !== '=') {
        const inner = src.slice(2, close);
        if (inner.length === 0) return undefined;
        return {
          type: 'highlight',
          raw: src.slice(0, close + 2),
          text: inner,
          tokens: this.lexer.inlineTokens(inner),
        };
      }
      from = close + 1;
    }
  },
};

/** `<br>`, `<br/>`, `<br />`: a hard break inside a table cell, literal text elsewhere. */
export const cellBreakTokenizer: TokenizerExtension = {
  name: 'cellBreak',
  level: 'inline',
  start: (src) => {
    const at = src.search(/<br\s?\/?>/);
    return at === -1 ? undefined : at;
  },
  tokenizer(src) {
    const m = /^<br ?\/?>/.exec(src);
    return m === null ? undefined : { type: 'cellBreak', raw: m[0] };
  },
};

const ID_MARKER = /^<!--[ \t]*id:[A-Za-z0-9_-]{1,64}[ \t]*-->/;

/** `<!-- id:abc -->`, a block-id marker: ignored. */
export const inlineIdMarkerTokenizer: TokenizerExtension = {
  name: 'idMarker',
  level: 'inline',
  start: (src) => {
    const at = src.indexOf('<!--');
    return at === -1 ? undefined : at;
  },
  tokenizer(src) {
    const m = ID_MARKER.exec(src);
    return m === null ? undefined : { type: 'idMarker', raw: m[0] };
  },
};
