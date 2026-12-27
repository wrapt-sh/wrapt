import type { Note, ShareRole, SpaceRole } from './types';

/*
 * Sharing one page with people (NTS-FR-91), as the screens say it. The server decides what a person
 * may read and do; `space_role` is null when only a share gives her the page, and the space's name
 * is then null too, so nothing here can show it.
 */

/** What a share can give, in the order of the role menus. */
export const SHARE_ROLES: readonly ShareRole[] = ['viewer', 'commenter', 'editor'];

export const ROLE_LABEL: Record<SpaceRole, string> = {
  viewer: 'Viewer',
  commenter: 'Commenter',
  editor: 'Editor',
  admin: 'Admin',
};

export const isShareRole = (value: string): value is ShareRole =>
  SHARE_ROLES.some((role) => role === value);

type Placed = Pick<Note, 'space' | 'space_role' | 'share_count'>;

/** The page is in the person's own private space. */
export const isOwnPrivate = (note: Pick<Note, 'space' | 'space_role'>): boolean =>
  note.space.kind === 'private' && note.space_role !== null;

/**
 * Whether the page is listed under Shared, not under its space: somebody shared it with the person,
 * or it is a private page of hers that she shared, so that Private always means "only me".
 */
export const isInShared = (note: Placed): boolean =>
  note.space_role === null || (isOwnPrivate(note) && note.share_count > 0);

/** The first step of the page's path: Shared, or its space. */
export const placeName = (note: Placed): string =>
  isInShared(note) ? 'Shared' : (note.space.name ?? 'Shared');

/** "1 person", "3 people". */
export const peopleCount = (count: number): string =>
  count === 1 ? '1 person' : `${String(count)} people`;
