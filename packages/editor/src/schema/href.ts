/**
 * Link destination policy (plan 4.2). Applied on every input path (Markdown parse, paste,
 * `parseHTML`, `setLink`) and on every output path (`renderHTML`, the Markdown serializer), so
 * a link mark that arrives from JSON or Yjs is never rendered live when its href is dangerous.
 */

/** C0 controls, DEL and C1 controls: they hide schemes from naive checks (`java\nscript:`). */
// eslint-disable-next-line no-control-regex
const CONTROL = /[\u0000-\u001f\u007f-\u009f]/;
const SCHEME = /^(?:https?|mailto|harness-file):/i;

/**
 * True for `http:`, `https:`, `mailto:`, `harness-file:` and app-relative paths that start with a
 * single `/`. No trimming: leading or trailing whitespace, control characters, protocol-relative
 * `//host` and `/\host` (browsers treat a backslash like a slash) are all rejected.
 */
export function isAllowedHref(href: unknown): href is string {
  if (typeof href !== 'string' || href === '') return false;
  if (CONTROL.test(href)) return false;
  if (/^\s|\s$/u.test(href)) return false;
  if (SCHEME.test(href)) return true;
  if (href.startsWith('/')) return href[1] !== '/' && href[1] !== '\\';
  return false;
}

/** The ADR-0014 file id shape: a UUID in canonical hyphenated form (any version). */
export const UUID_PATTERN = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i;

export function isUuid(value: unknown): value is string {
  return typeof value === 'string' && UUID_PATTERN.test(value);
}
