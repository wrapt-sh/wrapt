import { ListChecks } from 'lucide-react';
import type { ItemMenuEntry } from '../../components/shell/ItemMenu';
import { boardExtensions } from '../extensions';
import { AddWraptItem } from './AddWraptItem';
import { canConvertToTask } from './convert';
import { ConvertToTaskHost, convertRequest } from './ConvertToTask';
import { RefFaces } from './RefFaces';

/**
 * Plugs the Wrapt card parts into the board screen (BD4 T4, T5): the face resolver and entity
 * loading, the "Add Wrapt item" search of the Card tool, the Convert to task dialog and its item
 * menu entry (for stickies and cards the person may edit). Returns the function that takes them
 * out again (the board screen calls it when it closes). With Tasks off (`tasksEnabled` false, PL7)
 * the Convert to task dialog and its menu entry are not registered at all.
 */
export function registerCardExtensions(boardKey: string, tasksEnabled = true): () => void {
  const offs = [
    boardExtensions.overlays.register('cards.faces', (ui) => <RefFaces ui={ui} />),
    boardExtensions.overlays.register('cards.add', (ui) => <AddWraptItem ui={ui} />),
    ...(tasksEnabled
      ? [
          boardExtensions.overlays.register('cards.convert', (ui) => (
            <ConvertToTaskHost ui={ui} boardKey={boardKey} />
          )),
          boardExtensions.itemMenuExtras.register('cards.convert', (ui, id): ItemMenuEntry[] => {
            const item = ui.session.store.item(id);
            if (!canConvertToTask(item) || ui.state.get().readOnly) return [];
            return [
              {
                id: 'convert-to-task',
                label: 'Convert to task',
                icon: ListChecks,
                separated: true,
                run: () => {
                  ui.closeMenu();
                  convertRequest.set(id);
                },
              },
            ];
          }),
        ]
      : []),
  ];
  return () => {
    for (const off of offs) off();
    convertRequest.set(null);
  };
}
