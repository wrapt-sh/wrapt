/**
 * Whether the page is open on the computer that runs the server: the address is `localhost`,
 * `127.0.0.1` or `[::1]` (ADR-0123). Setup recommends "Just me, on this computer" there and
 * warns about plugins that need a public address.
 */
export function isLoopbackHost(hostname: string): boolean {
  const host = hostname.toLowerCase();
  return host === 'localhost' || host === '127.0.0.1' || host === '[::1]' || host === '::1';
}

/** {@link isLoopbackHost} for the host of a URL; false for a string that is not a URL. */
export function isLoopbackUrl(href: string): boolean {
  try {
    return isLoopbackHost(new URL(href).hostname);
  } catch {
    return false;
  }
}

/** The private IPv4 ranges, link-local included. */
const PRIVATE_IP = /^(10\.|192\.168\.|169\.254\.|172\.(1[6-9]|2\d|3[01])\.)/;

/**
 * Whether outside services can reach this address: HTTPS, and not this computer, a name of the
 * home network (`.local`) or a private IP. A public name that points home still counts as public.
 */
export function isPublicUrl(href: string): boolean {
  let url: URL;
  try {
    url = new URL(href);
  } catch {
    return false;
  }
  const host = url.hostname.toLowerCase();
  return (
    url.protocol === 'https:' &&
    !isLoopbackHost(host) &&
    !host.endsWith('.local') &&
    !PRIVATE_IP.test(host)
  );
}
