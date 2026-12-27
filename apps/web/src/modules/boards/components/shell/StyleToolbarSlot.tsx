import type { BoardUi } from '../../canvas/board-ui';
import { ConnectorOverlay } from '../../canvas/connectors/ConnectorOverlay';
import { ConnectorToolbar } from './ConnectorToolbar';
import { ItemMenu } from './ItemMenu';
import { StyleToolbar } from './StyleToolbar';

/**
 * The canvas's floating UI over the items: the style toolbar of the selected item (the connector
 * has its own), the connector overlay (route preview, connection dots, bend handles, label editor)
 * and the item menu. The canvas renders it in its overlay layer, inside the pointer-events-auto
 * container, and all of it is positioned with `worldToScreen` of the selection.
 */
export function StyleToolbarSlot({ ui }: { ui: BoardUi }) {
  return (
    <>
      <StyleToolbar ui={ui} />
      <ConnectorToolbar ui={ui} />
      <ConnectorOverlay ui={ui} />
      <ItemMenu ui={ui} />
    </>
  );
}
