import type { BoardVersion, RestoreOutcome } from './types';

/** A name is 1 to 255 characters (the server's rule). */
export const VERSION_LABEL_MAX = 255;
/** A board keeps at most this many versions; the server answers 409 past it. */
export const MAX_VERSIONS = 100;
/** The name of the safety version a restore saves first. */
export const BEFORE_RESTORE_LABEL = 'Before restore';

/** What is wrong with a version name, or undefined when it can be sent. */
export function versionNameProblem(name: string): string | undefined {
  const label = name.trim();
  if (label === '') return 'Enter a name.';
  if (label.length > VERSION_LABEL_MAX) {
    return `Use at most ${String(VERSION_LABEL_MAX)} characters.`;
  }
  return undefined;
}

/** The name of a named version, "Automatic" for one the system took. */
export function versionTitle(version: Pick<BoardVersion, 'kind' | 'label'>): string {
  const label = version.label ?? '';
  return version.kind === 'manual' && label !== '' ? label : 'Automatic';
}

/** "12 items", "1 item". */
export function itemsLabel(count: number): string {
  return `${String(count)} ${count === 1 ? 'item' : 'items'}`;
}

/** The toast text after a restore: what came back, what was set back, what was removed. */
export function restoreSummary(title: string, outcome: RestoreOutcome): string {
  return `“${title}”: ${String(outcome.restored)} restored, ${String(outcome.changed)} changed, ${String(outcome.removed)} removed.`;
}

/** Editors and owners save, restore and and delete (named versions only, as the backend allows editors); others read. */
export function canWriteVersions(role: string | undefined): boolean {
  return role === 'editor' || role === 'owner';
}

export function canDeleteVersion(
  role: string | undefined,
  version: Pick<BoardVersion, 'kind'>,
): boolean {
  return canWriteVersions(role) && version.kind === 'manual';
}
