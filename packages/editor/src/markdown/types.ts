/** A ProseMirror document node in JSON form (TipTap's `JSONContent` with a required `type`). */
export interface DocMark {
  type: string;
  attrs?: Record<string, unknown>;
}

export interface DocNode {
  type: string;
  attrs?: Record<string, unknown>;
  content?: DocNode[];
  marks?: DocMark[];
  text?: string;
}

/**
 * Mark names in schema rank order (the registry's `marks`): `link` outermost, `code` innermost.
 * `markdown.test.ts` asserts that this equals the registry.
 */
export const MARK_ORDER = [
  'link',
  'bold',
  'italic',
  'underline',
  'strike',
  'highlight',
  'code',
] as const;

/** A scalar attribute as text; anything else (an object, null, undefined) is the fallback. */
export const str = (value: unknown, fallback = ''): string =>
  typeof value === 'string' ? value : typeof value === 'number' ? String(value) : fallback;

export const markRank = (name: string): number => {
  const at = (MARK_ORDER as readonly string[]).indexOf(name);
  return at === -1 ? MARK_ORDER.length : at;
};

/** Callout variants, in the order of the registry. */
export const CALLOUT_VARIANTS = ['info', 'success', 'warning', 'danger'] as const;

/** The GitHub alert kind that each callout variant is written with. */
export const ALERT_OF_VARIANT: Record<string, string> = {
  info: 'NOTE',
  success: 'TIP',
  warning: 'WARNING',
  danger: 'CAUTION',
};
export const VARIANT_OF_ALERT: Record<string, string> = {
  NOTE: 'info',
  TIP: 'success',
  WARNING: 'warning',
  CAUTION: 'danger',
};
