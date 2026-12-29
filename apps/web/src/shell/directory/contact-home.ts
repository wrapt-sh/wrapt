import { parseRef } from '@wrapt/api-client/refs';
import { isModuleVisible, type Viewer } from '../gating';
import type { ResolvedRef } from '../refs/types';
import type { ModuleRegistry } from '../registry';

/** The search kinds of a contact. They have no module of their own: ⌘K finds them without the CRM. */
export const CONTACT_KINDS: readonly string[] = ['person', 'company'];

/** Whether `ref` is the key of a contact: a person (`P-214`) or an organization (`C-12`). */
export function isContactRef(ref: string): boolean {
  const parsed = parseRef(ref);
  return (
    parsed.ok &&
    parsed.value.type === 'key' &&
    (parsed.value.prefix === 'P' || parsed.value.prefix === 'C')
  );
}

/** Whether the viewer sees the CRM: a setting can hide it, and only the web app reads that one. */
export function crmVisible(registry: ModuleRegistry, viewer: Viewer): boolean {
  const crm = registry.get('crm');
  return crm !== undefined && isModuleVisible(crm, viewer);
}

/**
 * Who draws a contact (ADR-0126 section 9): the CRM, where the server's address for it is a page of
 * the CRM and the viewer sees the CRM; the shell's panel everywhere else. The server decides from
 * the plugins that know the contact and from what is switched off, so nothing here asks again.
 */
export function contactHome(
  resolved: Pick<ResolvedRef, 'url'>,
  crmIsVisible: boolean,
): 'crm' | 'panel' {
  return crmIsVisible && resolved.url?.startsWith('/crm/') === true ? 'crm' : 'panel';
}
