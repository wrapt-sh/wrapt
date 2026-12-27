import { Marked, type Token } from 'marked';
import { createSkipScanner } from './skip.ts';
import { linkTokenizer } from './tokenizers/link.ts';
import { detailsTokenizer, blockIdMarkerTokenizer } from './tokenizers/block.ts';
import {
  cellBreakTokenizer,
  entityRefTokenizer,
  highlightTokenizer,
  inlineIdMarkerTokenizer,
  mentionTokenizer,
  underlineTokenizer,
} from './tokenizers/inline.ts';

/**
 * The dedicated `Marked` instance of the Wrapt dialect (plan D4). Raw HTML is not parsed: the
 * `html` and `tag` tokenizers are overridden to return `undefined` (in marked 17 an override that
 * returns `false` falls back to marked's own tokenizer, so it would disable nothing), which makes
 * every HTML construct that is not one of the dialect's own forms literal text. That is also what
 * makes the result identical in Node and in a browser: nothing here touches the DOM.
 */

export function createMarked(): Marked {
  return new Marked({
    gfm: true,
    breaks: false,
    tokenizer: {
      html: () => undefined,
      tag: () => undefined,
      // `[^1]: note` is a footnote, not a link definition: literal text (plan 4.3 fallbacks)
      def: (src: string) => (/^ {0,3}\[\^/.test(src) ? undefined : false),
    },
    extensions: [
      detailsTokenizer,
      blockIdMarkerTokenizer,
      linkTokenizer,
      entityRefTokenizer,
      mentionTokenizer,
      underlineTokenizer,
      highlightTokenizer,
      cellBreakTokenizer,
      inlineIdMarkerTokenizer,
    ],
  });
}

export const marked: Marked = createMarked();

const BASE_SKIP = marked.Lexer.rules.inline['gfm']['blockSkip'];

type Rules = { inline: Record<string, RegExp | ReturnType<typeof createSkipScanner>> };

/** A fresh lexer over the dialect's instance (it keeps per-document state such as link references). */
export function createLexer() {
  const lexer = new marked.Lexer(marked.defaults);
  const tokenizer = (lexer as unknown as { tokenizer: { rules: Rules } }).tokenizer;
  tokenizer.rules = {
    ...tokenizer.rules,
    inline: { ...tokenizer.rules.inline, blockSkip: createSkipScanner(BASE_SKIP) },
  };
  return lexer;
}

export type { Token };
