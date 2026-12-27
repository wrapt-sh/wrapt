import type { AdminGroupId, SectionSpec, ShellAdminSectionId } from '@/shell/sdk/manifest';

/**
 * The groups of the Admin menu, in order, each under its subheading (admin-menu-groups plan D1).
 * Module sections name theirs with `SectionSpec.group`; one without it is a plugin's.
 */
export const ADMIN_GROUPS = [
  { id: 'workspace', title: 'Workspace' },
  { id: 'agents', title: 'Agents' },
  { id: 'plugins', title: 'Plugins' },
  { id: 'system', title: 'System' },
] as const satisfies readonly { id: AdminGroupId; title: string }[];

/**
 * The Admin sections the shell owns (ADR-0026 URL map), each in its group and in menu order within
 * it. `menuTitle` is the menu's label where it differs from the page's title. Costs left in D10
 * (SHL-FR-95); Agents and Privacy left with plan D3 until they are built.
 */
export const ADMIN_SECTIONS = [
  { id: 'projects', title: 'Projects', group: 'workspace' },
  { id: 'users', title: 'Users', group: 'workspace' },
  { id: 'signin', title: 'Sign-in', group: 'workspace' },
  { id: 'grants', title: 'Grants', group: 'workspace' },
  { id: 'integrations', title: 'Integrations', group: 'workspace' },
  { id: 'email', title: 'Email delivery', group: 'workspace' },
  { id: 'onboarding', title: 'Onboarding', group: 'workspace' },
  { id: 'plugins', title: 'Plugins', menuTitle: 'Manage plugins', group: 'plugins' },
  { id: 'instance', title: 'Instance', group: 'system' },
  { id: 'system', title: 'System', group: 'system' },
  { id: 'audit', title: 'Audit', group: 'system' },
] as const satisfies readonly {
  id: ShellAdminSectionId;
  title: string;
  menuTitle?: string;
  group: AdminGroupId;
}[];

/**
 * The sections a single-user Wrapt does not show (plan D6): with one person on this computer there
 * is nobody to invite, sign in or grant to. Their URLs go to Projects.
 */
export const SINGLE_USER_HIDDEN: readonly string[] = ['users', 'signin', 'grants'];

/** The group a module's Admin section is listed in: its own, or Plugins (plan D2). */
export const adminGroupOf = (section: SectionSpec): AdminGroupId => section.group ?? 'plugins';
