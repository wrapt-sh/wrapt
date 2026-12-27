/** Display helpers for Settings and Admin. */

const DATE = new Intl.DateTimeFormat('en-GB', { dateStyle: 'medium' });
const DATE_TIME = new Intl.DateTimeFormat('en-GB', { dateStyle: 'medium', timeStyle: 'short' });

/** `2 Oct 2026`, or `Never` for a missing or unreadable time. */
export function formatDate(iso: string | null | undefined, empty = 'Never'): string {
  if (!iso) return empty;
  const at = new Date(iso);
  return Number.isNaN(at.getTime()) ? empty : DATE.format(at);
}

/** `2 Oct 2026, 14:05`, or `Never`. */
export function formatDateTime(iso: string | null | undefined, empty = 'Never'): string {
  if (!iso) return empty;
  const at = new Date(iso);
  return Number.isNaN(at.getTime()) ? empty : DATE_TIME.format(at);
}

const BROWSERS: readonly [RegExp, string][] = [
  [/Edg(?:e|A|iOS)?\//, 'Edge'],
  [/OPR\/|Opera/, 'Opera'],
  [/Firefox\/|FxiOS\//, 'Firefox'],
  [/Chrome\/|CriOS\//, 'Chrome'],
  [/Safari\//, 'Safari'],
  [/curl\//i, 'curl'],
];

const SYSTEMS: readonly [RegExp, string][] = [
  [/Windows/, 'Windows'],
  [/iPhone|iPad|iPod/, 'iOS'],
  [/Android/, 'Android'],
  [/Mac OS X|Macintosh/, 'macOS'],
  [/CrOS/, 'ChromeOS'],
  [/Linux|X11/, 'Linux'],
];

/** A device label from a user agent: `Chrome on macOS`; `Unknown device` when nothing is known. */
export function summariseUserAgent(userAgent: string | null | undefined): string {
  if (!userAgent) return 'Unknown device';
  const browser = BROWSERS.find(([pattern]) => pattern.test(userAgent))?.[1];
  const system = SYSTEMS.find(([pattern]) => pattern.test(userAgent))?.[1];
  if (browser && system) return `${browser} on ${system}`;
  return browser ?? system ?? 'Unknown device';
}

const METHODS: Record<string, string> = {
  google: 'Google',
  password: 'Password',
  dev: 'Development sign-in',
};

/**
 * How a session signed in. A provider session shows the provider's name (`Acme SSO`), never the
 * method id; without a name it is `Single sign-on`.
 */
export function signInMethodLabel(method: string, providerName?: string | null): string {
  if (providerName) return providerName;
  if (method === 'oidc') return 'Single sign-on';
  return METHODS[method] ?? method;
}
