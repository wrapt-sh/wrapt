import type { BoardItem } from '../model/types.ts';
import { isAttachedEndpoint, parseEndpoint } from '../model/types.ts';
import { resolveConnectorItem } from './connector.ts';
import type { ResolvedConnector } from './connector.ts';

type Dependency = readonly [id: string, item: BoardItem | undefined];

interface RouteEntry {
  readonly route: ResolvedConnector | undefined;
  readonly connector: BoardItem;
  readonly deps: readonly Dependency[];
}

/** The item id an end names: its attachment, or for a free end the `was` attachment. */
function endItemId(raw: unknown): string | undefined {
  const end = parseEndpoint(raw);
  if (!end) return undefined;
  return isAttachedEndpoint(end) ? end.i : end.was?.i;
}

/**
 * Everything `resolveConnectorItem` reads besides the connector: the item each end names and that
 * item's parent frame (`resolveWorldRect`), as `[id, snapshot]`.
 */
function dependencies(
  connector: BoardItem,
  items: ReadonlyMap<string, BoardItem>,
): readonly Dependency[] {
  const deps: Dependency[] = [];
  for (const key of ['a', 'b']) {
    const itemId = endItemId(connector.c?.[key]);
    if (itemId === undefined) continue;
    const item = items.get(itemId);
    deps.push([itemId, item]);
    const parent = item?.g[5];
    if (parent !== undefined && parent !== null) deps.push([parent, items.get(parent)]);
  }
  return deps;
}

/**
 * Resolved connector routes, keyed by the connector snapshot. An entry stays valid while the
 * connector and the snapshots of the items it depends on are the same objects; with structurally
 * shared store snapshots that is exact.
 */
export class RouteCache {
  private readonly entries = new Map<string, RouteEntry>();

  get(connector: BoardItem, items: ReadonlyMap<string, BoardItem>): ResolvedConnector | undefined {
    const cached = this.entries.get(connector.id);
    if (
      cached?.connector === connector &&
      cached.deps.every(([depId, item]) => items.get(depId) === item)
    ) {
      return cached.route;
    }
    const route = resolveConnectorItem(connector, items);
    this.entries.set(connector.id, {
      route,
      connector,
      deps: dependencies(connector, items),
    });
    return route;
  }

  /** Drops the entries of connectors that are no longer in `items`. */
  prune(items: ReadonlyMap<string, BoardItem>): void {
    for (const connectorId of [...this.entries.keys()]) {
      if (!items.has(connectorId)) this.entries.delete(connectorId);
    }
  }

  clear(): void {
    this.entries.clear();
  }
}
