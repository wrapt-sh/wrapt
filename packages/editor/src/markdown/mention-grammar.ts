/**
 * The `@handle` grammar of `crates/modules/shell/impl/src/comments/mentions.rs`, shared by the
 * parser's tokenizer, `canonicalizeDoc` and the serializer's escaping so that all three agree.
 *
 * A handle is `@` followed by a letter or digit and up to 38 of `[A-Za-z0-9._-]`, preceded by the
 * start of the text or a character that cannot continue a word. Trailing `.`, `-` and `_` belong
 * to the sentence.
 */

export const HANDLE_MAX = 39;

/** `is_word` in mentions.rs: alphanumeric (Unicode) or one of `_ @ . / - + %`. */
export function isWordChar(ch: string): boolean {
  return /[\p{Alphabetic}\p{N}]/u.test(ch) || '_@./-+%'.includes(ch);
}

export const isHandleChar = (ch: string): boolean => /[A-Za-z0-9._-]/.test(ch);

/** A valid handle in canonical form (no `@`, ends with a letter or digit). */
export const HANDLE_PATTERN = /^[A-Za-z0-9](?:[A-Za-z0-9._-]{0,37}[A-Za-z0-9])?$/;

/**
 * The handle of the mention that starts at the `@` at `text[at]`, or null. `prev` is the
 * character before the `@` in the Markdown source (`''` at the start).
 */
export function matchMention(text: string, at: number, prev: string): string | null {
  if (text[at] !== '@') return null;
  if (prev !== '' && isWordChar(prev)) return null;
  let end = at + 1;
  while (end < text.length && isHandleChar(text[end] as string)) end++;
  let handle = text.slice(at + 1, end);
  handle = handle.replace(/[._-]+$/, '');
  if (!/^[A-Za-z0-9]/.test(handle) || handle.length > HANDLE_MAX) return null;
  const after = end < text.length ? (text[end] as string) : '';
  // a handle is followed by a non-word character (or the end): `@maya@x` is not one
  if (after === '@' || (after !== '' && /[\p{Alphabetic}\p{N}]/u.test(after) && after > '\u007f'))
    return null;
  return handle;
}
