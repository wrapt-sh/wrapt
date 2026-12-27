import { removeItems } from '@wrapt/board-engine';
import {
  Button,
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from '@wrapt/ui';
import { useRef } from 'react';
import type { BoardUi } from '../../canvas/board-ui';
import { frameName } from '../../canvas/frames/frame-ui';
import { useCell } from '../../canvas/frames/useFrames';

/**
 * The question a delete asks when a frame holds items (PRD-11, BRD-FR-35): "Delete frame only"
 * keeps the items, which move to the board where they were (the engine turns their frame-relative
 * positions into world ones), "Delete frame and items" removes them too. Each answer is one
 * transaction and one undo step. The dialog is mounted by the frame extension and opens when
 * `ui.frameDelete` holds the ids that were to be deleted (the Delete key, the item menu).
 */
export function FrameDeleteDialog({ ui }: { ui: BoardUi }) {
  const request = useCell(ui.frameDelete);
  const cancel = useRef<HTMLButtonElement>(null);
  if (request === null) return null;
  const store = ui.session.store;
  const ids = new Set(request);
  const frames = request.flatMap((id) => {
    const item = store.item(id);
    return item?.t === 'frame' ? [item] : [];
  });
  const inside = store.sortedItems().filter((item) => {
    const parent = item.g[5];
    return parent !== null && ids.has(parent) && !ids.has(item.id);
  }).length;
  const subject =
    frames.length === 1 && frames[0] !== undefined
      ? `"${frameName(frames[0])}"`
      : `${String(frames.length)} frames`;
  const close = (): void => {
    ui.frameDelete.set(null);
  };
  const answer = (frameChildren: 'keep' | 'delete'): void => {
    close();
    store.gestureEnd();
    removeItems(store, request, { frameChildren });
    store.gestureEnd();
  };
  return (
    <Dialog
      open
      onOpenChange={(next) => {
        if (!next) close();
      }}
    >
      <DialogContent initialFocus={cancel}>
        <DialogHeader>
          <DialogTitle>{`Delete ${subject}?`}</DialogTitle>
          <DialogDescription>
            {`It holds ${String(inside)} ${inside === 1 ? 'item' : 'items'}. Keep them on the board, or delete them with the frame. Undo brings everything back.`}
          </DialogDescription>
        </DialogHeader>
        <DialogFooter>
          <Button ref={cancel} variant="ghost" onClick={close}>
            Cancel
          </Button>
          <Button
            onClick={() => {
              answer('keep');
            }}
          >
            Delete frame only
          </Button>
          <Button
            className="text-bad"
            onClick={() => {
              answer('delete');
            }}
          >
            Delete frame and items
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
