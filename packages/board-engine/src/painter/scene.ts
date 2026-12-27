import type { Rect } from '../geometry/rect.ts';
import type { IndexEntry } from '../index-spatial/board-index.ts';
import type { BoardItem } from '../model/types.ts';
import type { ResolvedConnector } from '../router/connector.ts';
import { RouteCache } from '../router/route-cache.ts';

/** What a scene reads from a board (a `BoardStore` satisfies it). */
export interface SceneSource {
  readonly revision: number;
  readonly orderRevision: number;
  readonly index: { search(rect: Rect): IndexEntry[] };
  items(): ReadonlyMap<string, BoardItem>;
  sortedItems(): readonly BoardItem[];
}

/**
 * The painter's view of a board: index candidates for a rectangle in paint order and cached
 * connector routes, without reading the whole item list on every frame.
 */
export class BoardScene {
  private readonly source: SceneSource;
  private readonly routes: RouteCache;
  private positions = new Map<string, number>();
  private builtFor: number | undefined = undefined;

  constructor(source: SceneSource, routes: RouteCache = new RouteCache()) {
    this.source = source;
    this.routes = routes;
  }

  /** The store's snapshot map (unprojected geometry). */
  items(): ReadonlyMap<string, BoardItem> {
    return this.source.items();
  }

  private order(): Map<string, number> {
    const revision = this.source.orderRevision;
    if (this.builtFor !== revision) {
      const positions = new Map<string, number>();
      for (const [index, item] of this.source.sortedItems().entries()) {
        positions.set(item.id, index);
      }
      this.positions = positions;
      this.builtFor = revision;
      this.routes.prune(this.source.items());
    }
    return this.positions;
  }

  /** The items whose index entry meets `rect`, in paint order: frames first, then by `(z, id)`. */
  candidates(rect: Rect): BoardItem[] {
    const positions = this.order();
    const items = this.source.items();
    const seen = new Set<string>();
    const found: BoardItem[] = [];
    for (const entry of this.source.index.search(rect)) {
      if (seen.has(entry.id)) continue;
      seen.add(entry.id);
      const item = items.get(entry.id);
      if (item) found.push(item);
    }
    const position = (item: BoardItem): number => positions.get(item.id) ?? Number.MAX_SAFE_INTEGER;
    return found.sort((a, b) => {
      const frames = Number(b.t === 'frame') - Number(a.t === 'frame');
      return frames !== 0 ? frames : position(a) - position(b);
    });
  }

  route(connector: BoardItem): ResolvedConnector | undefined {
    return this.routes.get(connector, this.source.items());
  }
}
