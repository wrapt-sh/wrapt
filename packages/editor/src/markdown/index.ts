/** `@wrapt/editor/markdown`: headless Wrapt Markdown. Pure; the same output in Node and browsers. */
import type { JSONContent } from '@tiptap/core';
import { canonicalizeDoc as canonicalize } from './canonicalize.ts';
import { parseMarkdown as parse } from './parse.ts';
import { serializeMarkdown as serialize } from './serialize.ts';
import type { DocNode } from './types.ts';

export type { DocMark, DocNode } from './types.ts';

/** Parses Wrapt Markdown into a `harness-doc` v1 document in the canonical domain. */
export function parseMarkdown(markdown: string): JSONContent {
  return parse(markdown);
}

/** Serializes a document (canonicalized first) to Wrapt Markdown; ends with one newline unless empty. */
export function serializeMarkdown(doc: JSONContent): string {
  return serialize(doc as DocNode);
}

/** Maps any valid document into the canonical domain (what Markdown can express). Idempotent. */
export function canonicalizeDoc(doc: JSONContent): JSONContent {
  return canonicalize(doc as DocNode);
}

/** Parse, then serialize: the canonical Markdown of `markdown`. */
export function normalizeMarkdown(markdown: string): string {
  return serialize(parse(markdown));
}
