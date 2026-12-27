/*
 * Pasted text that names a Wrapt entity (BD4 T4): `T-205`, `[[T-205]]` or the link to it
 * (`https://<this app>/tasks/T-205`) becomes a Wrapt card instead of a text item. The prefixes
 * are the cards' (`T-`, `N-`, `M-`, `TH-`, `L-`, `C-`, `D-`, `P-`, `AB-`); anything else is text.
 */

const KEY = /^(T|N|M|TH|L|C|D|P|AB)-([1-9][0-9]{0,9})$/;

function keyOf(text: string): string | undefined {
  const upper = text.toUpperCase();
  return KEY.test(upper) ? upper : undefined;
}

/** The entity key of pasted `text`, or undefined when it is not just a reference. */
export function parsePastedRef(text: string, origin?: string): string | undefined {
  const trimmed = text.trim();
  if (trimmed === '' || /\s/.test(trimmed)) {
    // `[[T-205]]` may carry spaces inside the brackets.
    const wiki = /^\[\[\s*([A-Za-z]+-\d+)\s*\]\]$/.exec(trimmed);
    return wiki?.[1] === undefined ? undefined : keyOf(wiki[1]);
  }
  const wiki = /^\[\[([A-Za-z]+-\d+)\]\]$/.exec(trimmed);
  if (wiki?.[1] !== undefined) return keyOf(wiki[1]);
  const direct = keyOf(trimmed);
  if (direct !== undefined) return direct;
  if (!/^https?:\/\//i.test(trimmed)) return undefined;
  try {
    const url = new URL(trimmed);
    const here = origin ?? (typeof window === 'undefined' ? undefined : window.location.origin);
    if (here === undefined || url.origin !== here) return undefined;
    const segments = url.pathname.split('/').filter((part) => part !== '');
    return segments.length === 2 ? keyOf(decodeURIComponent(segments[1] ?? '')) : undefined;
  } catch {
    return undefined;
  }
}
