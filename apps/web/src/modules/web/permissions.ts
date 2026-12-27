import type { Role } from '@/shell/sdk';

/**
 * Who sees write controls (D9): members and admins write goals and virtual events; guests read.
 * The SPA is a human session; agent principals are refused by the server (`403
 * agent_write_unavailable`), which the dialogs show as the refusal's sentence.
 */
export const canWrite = (role: Role): boolean => role !== 'guest';

/** The admin section holds properties, hosts, consent and channel rules (admins only). */
export const isAdmin = (role: Role): boolean => role === 'admin';

/** `/admin/web.web`: the Web analytics admin section (group 7, section id `web`). */
export const ADMIN_HREF = '/admin/web.web';
