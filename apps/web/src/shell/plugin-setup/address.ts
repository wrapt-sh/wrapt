/** The address of a site or an app as a person types it, and the names made from it. */

const IPV4 = /^\d{1,3}(?:\.\d{1,3}){3}$/;
/** A host as the server accepts one (`property_host`). */
const HOST = /^[a-z0-9](?:[a-z0-9-]*[a-z0-9])?(?:\.[a-z0-9](?:[a-z0-9-]*[a-z0-9])?)*$/;

/**
 * The host of what was typed, or null while it is not an address yet. Visits are matched by the
 * host alone, so a port is left out.
 */
export function hostOf(typed: string): string | null {
  const text = typed.trim();
  if (text === '' || /\s|@/.test(text)) return null;
  let host: string;
  try {
    host = new URL(/^[a-z][a-z0-9+.-]*:\/\//i.test(text) ? text : `https://${text}`).hostname;
  } catch {
    return null;
  }
  host = host.toLowerCase().replace(/\.$/, '');
  if (!HOST.test(host) || host.length > 253) return null;
  return host.includes('.') || host === 'localhost' ? host : null;
}

/**
 * The domain the visitor's cookie is set for: the site with its subdomains, so an app at
 * `app.acme.example` knows a visitor of `acme.example` (ADR-0062). Null leaves it to the browser.
 */
export function cookieDomainOf(host: string): string | null {
  if (!host.includes('.') || IPV4.test(host)) return null;
  return host.replace(/^www\./, '');
}

/** A slug for the address, with room for a number (`freeName`) in the 63 characters it may have. */
export const slugOf = (host: string): string =>
  host
    .replace(/^www\./, '')
    .replaceAll('.', '-')
    .slice(0, 57)
    .replace(/-+$/, '');

/** `base`, or the next one with a number that is not taken. */
export function freeName(base: string, taken: ReadonlySet<string>): string {
  if (!taken.has(base)) return base;
  let n = 2;
  while (taken.has(`${base}-${String(n)}`)) n += 1;
  return `${base}-${String(n)}`;
}
