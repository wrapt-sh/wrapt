import { LayoutTemplate } from 'lucide-react';
import { useSyncExternalStore } from 'react';
import type { ItemMenuEntry } from '../../components/shell/ItemMenu';
import { SaveFrameTemplateDialog } from '../../components/shell/SaveFrameTemplateDialog';
import type { BoardRecord } from '../../types';
import { boardExtensions } from '../extensions';
import { frameTemplateRequest } from './template-state';

type BoardRole = NonNullable<BoardRecord['my_role']>;

function FrameTemplateDialogHost({ boardKey }: { boardKey: string }) {
  const request = useSyncExternalStore(
    frameTemplateRequest.subscribe,
    frameTemplateRequest.get,
    frameTemplateRequest.get,
  );
  if (request === null) return null;
  return (
    <SaveFrameTemplateDialog
      boardKey={boardKey}
      frameId={request.frameId}
      frameTitle={request.title}
      onClose={() => {
        frameTemplateRequest.set(null);
      }}
    />
  );
}

/**
 * Plugs "Save as template…" into the menu of a frame and the dialog it opens into the overlay
 * slot (BD7c2). Editors and owners get the entry; the server still decides who may save.
 * Returns the function that takes them out again.
 */
export function registerFrameTemplateExtensions(
  boardKey: string,
  role?: BoardRole | null,
): () => void {
  const offMenu = boardExtensions.itemMenuExtras.register(
    'frames.template',
    (ui, id): ItemMenuEntry[] => {
      const item = ui.session.store.item(id);
      const mayEdit = role === 'owner' || role === 'editor';
      if (item?.t !== 'frame' || ui.state.get().readOnly || !mayEdit) return [];
      const title = item.d['title'];
      return [
        {
          id: 'save-frame-template',
          label: 'Save as template…',
          icon: LayoutTemplate,
          separated: true,
          run: () => {
            ui.closeMenu();
            frameTemplateRequest.set({
              frameId: id,
              title: typeof title === 'string' && title.trim() !== '' ? title : 'Frame',
            });
          },
        },
      ];
    },
  );
  const offDialog = boardExtensions.overlays.register('frames.template-dialog', () => (
    <FrameTemplateDialogHost boardKey={boardKey} />
  ));
  return () => {
    offMenu();
    offDialog();
    frameTemplateRequest.set(null);
  };
}
