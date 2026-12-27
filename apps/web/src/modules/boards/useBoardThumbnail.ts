import { useEffect } from 'react';
import { invalidateBoardData } from './invalidation';
import type { BoardSession } from './canvas/session';
import { createThumbnailScheduler, writeBoardThumbnail } from './thumbnail';

/**
 * Keeps the board's thumbnail fresh while this person edits it: 30 s after an edit and on leaving
 * the board, at most once a minute. Nothing is written for viewers, commenters or a read-only
 * session. A failure is logged and ignored; it never blocks the screen.
 */
export function useBoardThumbnail(
  boardKey: string,
  session: BoardSession,
  canWrite: boolean,
): void {
  useEffect(() => {
    const scheduler = createThumbnailScheduler({
      write: () => writeBoardThumbnail(boardKey, session.store.sortedItems()),
      canWrite: () => canWrite,
      onWritten: () => {
        invalidateBoardData();
      },
      onError: (error) => {
        console.warn('The board thumbnail was not saved.', error);
      },
    });
    // Only this person's own changes count (a transaction applied from the server is not local).
    const onTransaction = (transaction: { local: boolean }): void => {
      if (transaction.local) scheduler.noteEdit();
    };
    session.doc.on('afterTransaction', onTransaction);
    return () => {
      session.doc.off('afterTransaction', onTransaction);
      scheduler.flush();
      scheduler.dispose();
    };
  }, [boardKey, session, canWrite]);
}
