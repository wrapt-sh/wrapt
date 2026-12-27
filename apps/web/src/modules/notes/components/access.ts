import type { SpaceRole } from '../types';

/** Editors and admins of a space add, change, move and trash its pages. */
export const canEdit = (role: SpaceRole | null | undefined): boolean =>
  role === 'editor' || role === 'admin';
