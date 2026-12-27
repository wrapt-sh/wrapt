import { formatRef, parseRef } from '@/shell/sdk';

/** The ref a page is attached to when `attach` is a plain key ref (`T-205`); anything else is ignored. */
export function attachTarget(attach: string | undefined): string | null {
  if (attach === undefined) return null;
  const parsed = parseRef(attach);
  if (!parsed.ok || parsed.value.type !== 'key' || parsed.value.child) return null;
  return formatRef({ type: 'key', prefix: parsed.value.prefix, number: parsed.value.number });
}
