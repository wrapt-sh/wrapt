import {
  resolveConnectorItem,
  matchesTagFilter,
  resolveWorldRect,
  type BoardItem,
  type WorldRect,
} from '@wrapt/board-engine';
import { memo, type ComponentType } from 'react';
import type { BoardUi } from './board-ui';
import { connectorModel, ghostedItems } from './connectors/connector-ui';
import { ConnectorView } from './connectors/ConnectorLayer';
import { Card } from './items/Card';
import { Embed } from './items/Embed';
import { FileCard } from './items/FileCard';
import { Frame } from './items/Frame';
import { Image } from './items/Image';
import type { ItemViewProps } from './items/Item';
import { RefCard } from './items/RefCard';
import { Shape } from './items/Shape';
import { Sticky } from './items/Sticky';
import { Stroke } from './items/Stroke';
import { Table } from './items/Table';
import { Text } from './items/Text';
import { useStoreChange } from './store-hooks';
import { BoardUiContext, usePreview, useBoardUiState, useTagFilter } from './ui-hooks';

/**
 * The DOM view of each item type drawn as a box. Connectors are not boxes: each is its own SVG
 * (`ConnectorView`), mounted by the layer at its rank. Frames are boxes too; Wrapt cards plug in
 * here.
 */
export const ITEM_VIEWS: Readonly<Record<string, ComponentType<ItemViewProps>>> = {
  sticky: Sticky,
  text: Text,
  shape: Shape,
  card: Card,
  ref_card: RefCard,
  image: Image,
  frame: Frame,
  stroke: Stroke,
  table: Table,
  embed: Embed,
  file: FileCard,
};

function sameRect(a: WorldRect, b: WorldRect): boolean {
  return a.x === b.x && a.y === b.y && a.w === b.w && a.h === b.h && a.r === b.r;
}

function sameItem(a: BoardItem, b: BoardItem): boolean {
  return (
    a === b ||
    (a.t === b.t &&
      a.up === b.up &&
      a.z === b.z &&
      a.lock === b.lock &&
      a.text === b.text &&
      JSON.stringify(a.s) === JSON.stringify(b.s) &&
      JSON.stringify(a.d) === JSON.stringify(b.d))
  );
}

/** One item: re-rendered only when its own geometry, content or flags change. */
const ItemView = memo(
  function ItemView(props: ItemViewProps) {
    const View = ITEM_VIEWS[props.item.t];
    return View === undefined ? null : <View {...props} />;
  },
  (a, b) =>
    a.selected === b.selected &&
    a.editing === b.editing &&
    a.dim === b.dim &&
    sameRect(a.rect, b.rect) &&
    sameItem(a.item, b.item),
);

/**
 * The DOM items of the viewport, in stacking order. `ids` come from the culling (only items that
 * intersect the viewport are mounted). While a gesture is under way the engine's ghosts move the
 * dragged items on screen without touching the document: a ghost with an id overrides that item's
 * rectangle and rotation until release, and the connectors attached to it follow the ghost.
 */
export function ItemLayer({ ui, ids }: { ui: BoardUi; ids: readonly string[] }) {
  const store = ui.session.store;
  useStoreChange(store, 'doc');
  useStoreChange(store, 'selection');
  const preview = usePreview(ui);
  const { editingId } = useBoardUiState(ui);
  const tags = useTagFilter(ui);
  const items = store.items();
  const selected = new Set(store.selection);
  const ghosts = new Map<string, { rect: WorldRect }>();
  for (const ghost of preview?.ghosts ?? []) {
    if (ghost.id !== null) ghosts.set(ghost.id, { rect: { ...ghost.rect, r: ghost.rotation } });
  }
  // Connectors route against the geometry on screen: the ghosts, else the document.
  const geometry = ghosts.size === 0 ? items : ghostedItems(items, ghosts);
  return (
    <BoardUiContext value={ui}>
      {ids.map((id) => {
        const item = items.get(id);
        if (!item) return null;
        if (item.t === 'connector') {
          const resolved = resolveConnectorItem(item, geometry);
          if (!resolved) return null;
          return (
            <ConnectorView
              key={id}
              model={connectorModel(item, resolved)}
              selected={selected.has(id)}
              editing={editingId === id}
            />
          );
        }
        const rect = ghosts.get(id)?.rect ?? resolveWorldRect(items, id);
        if (!rect) return null;
        return (
          <ItemView
            key={id}
            item={item}
            rect={rect}
            selected={selected.has(id)}
            editing={editingId === id}
            dim={tags.length > 0 && !matchesTagFilter(item, tags)}
          />
        );
      })}
    </BoardUiContext>
  );
}
