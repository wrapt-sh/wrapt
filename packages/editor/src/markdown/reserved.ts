import { formatRef, parseRef } from '@wrapt/api-client/refs';
import type { DocNode } from './types.ts';

/**
 * Reserved Wrapt fences (plan 4.3, step 9). One predicate shared by the parser and
 * `canonicalizeDoc`: a `harness-embed` fence whose body is a ref `parseRef` accepts is an
 * `entityCard`; a `harness-subpage` fence whose body is a page key `N-<n>` is a `childPage`.
 * Any other body stays a code block.
 */

/** The canonical page key `N-12` for `body`, or null. */
export function pageKey(body: string): string | null {
  const parsed = parseRef(body);
  if (!parsed.ok || parsed.value.type !== 'key') return null;
  const { prefix, child, anchor } = parsed.value;
  if (prefix !== 'N' || child !== undefined || anchor !== undefined) return null;
  return formatRef(parsed.value);
}

/** The canonical ref string for `body`, or null. */
export function canonicalRef(body: string): string | null {
  const parsed = parseRef(body);
  return parsed.ok ? formatRef(parsed.value) : null;
}

/** The node a code block with this language and text means, or null when it is just code. */
export function reservedFenceNode(language: string | null, text: string): DocNode | null {
  const body = text.endsWith('\n') ? text.slice(0, -1) : text;
  if (language === 'harness-embed') {
    const ref = canonicalRef(body);
    return ref === null ? null : { type: 'entityCard', attrs: { ref } };
  }
  if (language === 'harness-subpage') {
    const key = pageKey(body);
    return key === null ? null : { type: 'childPage', attrs: { note_id: key } };
  }
  return null;
}
