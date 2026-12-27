import { MessageSquare } from 'lucide-react';
import type { ItemMenuEntry } from '../../components/shell/ItemMenu';
import { boardExtensions } from '../extensions';
import { CommentsPanel } from './CommentsList';
import { itemRect } from './jump';
import { canUseComments, closeComments, closeThread } from './panel-state';
import { CommentPins } from './Pins';

/**
 * Plugs the board's comments into the overlay slots and the item menu (BD4 T6, BRD-FR-39): the
 * pins with their thread popover, the list opened from the header, and the item menu's Comment
 * entry. `role` is the person's role on the board (viewers have comments off). Returns the
 * function that takes them out again.
 */
export function registerCommentsExtensions(boardKey: string, role: string | undefined): () => void {
  const offPanel = boardExtensions.overlays.register('comments.panel', (ui) => (
    <CommentsPanel ui={ui} boardKey={boardKey} boardRole={role} />
  ));
  const offPins = boardExtensions.overlays.register('comments.pins', (ui) => (
    <CommentPins ui={ui} boardKey={boardKey} boardRole={role} />
  ));
  const offMenu = canUseComments(role)
    ? boardExtensions.itemMenuExtras.register('comments.item', (ui, id): ItemMenuEntry[] => [
        {
          id: 'comment',
          label: 'Comment',
          icon: MessageSquare,
          run: () => {
            ui.closeMenu();
            const rect = itemRect(ui, id);
            ui.commentRequest.set({ point: { x: rect?.x ?? 0, y: rect?.y ?? 0 }, itemId: id });
          },
        },
      ])
    : () => undefined;
  return () => {
    offPanel();
    offPins();
    offMenu();
    closeComments();
    closeThread();
  };
}
