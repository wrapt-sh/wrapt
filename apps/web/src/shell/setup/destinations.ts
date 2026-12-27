/**
 * Where "Open" takes an administrator for a setup step: the Admin section (`/admin/$section`) that
 * finishes it. A step this build does not know (a later registry addition) opens Admin, Instance,
 * where it is listed.
 */
const ADMIN_SECTION_OF: ReadonlyMap<string, string> = new Map([
  ['instance', 'instance'],
  ['sign_in', 'signin'],
  ['project', 'projects'],
  ['plugins', 'plugins'],
  ['runner', 'runners'],
  // The AI accounts live in the seat pool, the Threads module's Admin section (`threads.pool`);
  // the provider step is the same accounts (Admin, Agents left with admin-menu-groups D3).
  ['provider', 'threads.pool'],
  ['ai', 'threads.pool'],
  ['mail', 'system'],
]);

export function stepSection(id: string): string {
  return ADMIN_SECTION_OF.get(id) ?? 'instance';
}
