import { Pencil } from 'lucide-react';
import { FrameDeleteDialog } from '../../components/shell/FrameDeleteDialog';
import { FramePanel } from '../../components/shell/FramePanel';
import type { ItemMenuEntry } from '../../components/shell/ItemMenu';
import { PresentMode } from '../../components/shell/PresentMode';
import { boardExtensions } from '../extensions';

/**
 * Plugs the frame parts into the board screen: the panel in the left slot, Present mode and the
 * delete question in the overlay slot, and "Rename frame" in the menu of a frame. Returns the
 * function that takes them out again (the board screen calls it when it closes).
 */
export function registerFrameExtensions(): () => void {
  const offs = [
    boardExtensions.panels.register('frames.panel', (ui) => <FramePanel ui={ui} />),
    boardExtensions.overlays.register('frames.present', (ui) => <PresentMode ui={ui} />),
    boardExtensions.overlays.register('frames.delete', (ui) => <FrameDeleteDialog ui={ui} />),
    boardExtensions.itemMenuExtras.register('frames.rename', (ui, id): ItemMenuEntry[] => {
      const item = ui.session.store.item(id);
      if (item?.t !== 'frame') return [];
      return [
        {
          id: 'rename-frame',
          label: 'Rename frame',
          icon: Pencil,
          disabled: item.lock || ui.state.get().readOnly,
          run: () => {
            ui.closeMenu();
            ui.startEditing(id);
          },
        },
      ];
    }),
  ];
  return () => {
    for (const off of offs) off();
  };
}
