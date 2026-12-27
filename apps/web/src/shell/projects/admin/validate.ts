import { RESERVED_SEGMENTS } from '../rewrite';
import { PROJECT_MODULES } from './labels';

/** `^[a-z][a-z0-9-]{1,39}$` of the server's slug rule. */
export const SLUG_FORMAT = /^[a-z][a-z0-9-]{1,39}$/;

/** The address a name suggests (`mockup` `MODALS.newproject`). */
export function slugFromName(name: string): string {
  return name
    .toLowerCase()
    .replace(/[^a-z0-9]+/g, '-')
    .replace(/^-|-$/g, '')
    .slice(0, 40);
}

/**
 * The words an address may not be: the shell segments of ADR-0112, every module base path of the
 * registry and every module id (`ab` and `web` are ids whose base path differs).
 */
export function reservedAddresses(moduleBasePaths: readonly string[]): ReadonlySet<string> {
  const fromPaths = moduleBasePaths
    .map((path) => path.split('/')[1] ?? '')
    .filter((segment) => segment !== '');
  return new Set([...RESERVED_SEGMENTS, ...fromPaths, ...PROJECT_MODULES.map((m) => m.id)]);
}

/** The message under an address that cannot be used, or `null` (the server has the last word). */
export function addressProblem(slug: string, reserved: ReadonlySet<string>): string | null {
  if (!SLUG_FORMAT.test(slug))
    return 'The address needs 2 to 40 lowercase letters, digits or dashes, starting with a letter.';
  if (reserved.has(slug)) return `The address /${slug} is reserved.`;
  return null;
}

/** `owner/name` of a GitHub repository. */
export const REPO_FORMAT = /^[A-Za-z0-9](?:[A-Za-z0-9-]{0,37}[A-Za-z0-9])?\/[A-Za-z0-9._-]{1,100}$/;
