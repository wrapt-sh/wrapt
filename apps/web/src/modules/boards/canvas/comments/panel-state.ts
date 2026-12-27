import { useSyncExternalStore } from 'react';
import type { CommentAnchor } from '@/shell/sdk';
import { Cell } from '../board-ui';

/** Whether the header "Comments" list is open (the board menu and the header button open it). */
export const commentsOpen = new Cell<boolean>(false);

/** The list's tab: threads still open, or resolved ones. */
export type CommentsFilter = 'open' | 'resolved';
export const commentsFilter = new Cell<CommentsFilter>('open');

/**
 * The thread whose popover is open: the anchor it sits at and its root comment id. A null root is
 * a thread that does not exist yet (a click of the comment tool); the first comment creates it.
 */
export interface ActiveThread {
  anchor: CommentAnchor;
  rootId: string | null;
}
export const activeThread = new Cell<ActiveThread | null>(null);

export function openComments(): void {
  commentsOpen.set(true);
}

export function closeComments(): void {
  commentsOpen.set(false);
}

export function openThread(anchor: CommentAnchor, rootId: string | null = null): void {
  activeThread.set({ anchor, rootId });
}

export function closeThread(): void {
  activeThread.set(null);
}

export function useCommentsOpen(): boolean {
  return useSyncExternalStore(commentsOpen.subscribe, commentsOpen.get, commentsOpen.get);
}

/** Viewers have comments off (BRD-FR-24); commenters, editors and owners can read and post. */
export function canUseComments(role: string | undefined): boolean {
  return role !== undefined && role !== 'viewer';
}
