/** An axis-aligned box; indexed items carry these four fields (and anything else). */
export interface Box {
  minX: number;
  minY: number;
  maxX: number;
  maxY: number;
}

interface LeafNode<T extends Box> extends Box {
  leaf: true;
  items: T[];
}

interface InnerNode<T extends Box> extends Box {
  leaf: false;
  nodes: Node<T>[];
}

type Node<T extends Box> = LeafNode<T> | InnerNode<T>;

const DEFAULT_MAX_ENTRIES = 9;

function area(box: Box): number {
  return (box.maxX - box.minX) * (box.maxY - box.minY);
}

function margin(box: Box): number {
  return box.maxX - box.minX + (box.maxY - box.minY);
}

function intersects(a: Box, b: Box): boolean {
  return b.minX <= a.maxX && b.minY <= a.maxY && b.maxX >= a.minX && b.maxY >= a.minY;
}

function contains(outer: Box, inner: Box): boolean {
  return (
    outer.minX <= inner.minX &&
    outer.minY <= inner.minY &&
    inner.maxX <= outer.maxX &&
    inner.maxY <= outer.maxY
  );
}

function intersectionArea(a: Box, b: Box): number {
  const w = Math.min(a.maxX, b.maxX) - Math.max(a.minX, b.minX);
  const h = Math.min(a.maxY, b.maxY) - Math.max(a.minY, b.minY);
  return w > 0 && h > 0 ? w * h : 0;
}

function enlargedArea(a: Box, b: Box): number {
  return (
    (Math.max(a.maxX, b.maxX) - Math.min(a.minX, b.minX)) *
    (Math.max(a.maxY, b.maxY) - Math.min(a.minY, b.minY))
  );
}

function boxOf(entries: readonly Box[], from: number, to: number): Box {
  const box: Box = { minX: Infinity, minY: Infinity, maxX: -Infinity, maxY: -Infinity };
  for (let i = from; i < to; i += 1) {
    const entry = entries[i];
    if (!entry) continue;
    box.minX = Math.min(box.minX, entry.minX);
    box.minY = Math.min(box.minY, entry.minY);
    box.maxX = Math.max(box.maxX, entry.maxX);
    box.maxY = Math.max(box.maxY, entry.maxY);
  }
  return box;
}

function extend(target: Box, other: Box): void {
  target.minX = Math.min(target.minX, other.minX);
  target.minY = Math.min(target.minY, other.minY);
  target.maxX = Math.max(target.maxX, other.maxX);
  target.maxY = Math.max(target.maxY, other.maxY);
}

function setBox(target: Box, source: Box): void {
  target.minX = source.minX;
  target.minY = source.minY;
  target.maxX = source.maxX;
  target.maxY = source.maxY;
}

function emptyLeaf<T extends Box>(): LeafNode<T> {
  return {
    leaf: true,
    items: [],
    minX: Infinity,
    minY: Infinity,
    maxX: -Infinity,
    maxY: -Infinity,
  };
}

function entriesOf<T extends Box>(node: Node<T>): readonly Box[] {
  return node.leaf ? node.items : node.nodes;
}

function recalc<T extends Box>(node: Node<T>): void {
  const entries = entriesOf(node);
  setBox(node, boxOf(entries, 0, entries.length));
}

function totalMargin(sorted: readonly Box[], min: number): number {
  let sum = 0;
  for (let k = min; k <= sorted.length - min; k += 1) {
    sum += margin(boxOf(sorted, 0, k)) + margin(boxOf(sorted, k, sorted.length));
  }
  return sum;
}

// Splits an overfull entry list in two: along the axis with the smaller margin sum, at the index
// with the least overlap (then the least total area) between the halves.
function splitEntries<E extends Box>(entries: readonly E[], min: number): [E[], E[]] {
  const byX = [...entries].sort((a, b) => a.minX - b.minX || a.maxX - b.maxX);
  const byY = [...entries].sort((a, b) => a.minY - b.minY || a.maxY - b.maxY);
  const sorted = totalMargin(byX, min) <= totalMargin(byY, min) ? byX : byY;
  let bestIndex = min;
  let bestOverlap = Infinity;
  let bestArea = Infinity;
  for (let k = min; k <= sorted.length - min; k += 1) {
    const left = boxOf(sorted, 0, k);
    const right = boxOf(sorted, k, sorted.length);
    const overlap = intersectionArea(left, right);
    const total = area(left) + area(right);
    if (overlap < bestOverlap || (overlap === bestOverlap && total < bestArea)) {
      bestOverlap = overlap;
      bestArea = total;
      bestIndex = k;
    }
  }
  return [sorted.slice(0, bestIndex), sorted.slice(bestIndex)];
}

/**
 * A dynamic R-tree over boxes with the API of `rbush`: `insert`, `remove`, `load` (bulk, by
 * overlap-minimising top-down packing), `search`, `collides`, `all` and `clear`. Boxes that touch
 * count as intersecting. An item's box must not change while it is in the tree: `remove` it first
 * (with its old box) and `insert` it again.
 */
export class BoxIndex<T extends Box> {
  private root: Node<T> = emptyLeaf<T>();
  private height = 1;
  private count = 0;
  private readonly maxEntries: number;
  private readonly minEntries: number;

  constructor(maxEntries = DEFAULT_MAX_ENTRIES) {
    this.maxEntries = Math.max(4, Math.floor(maxEntries));
    this.minEntries = Math.max(2, Math.ceil(this.maxEntries * 0.4));
  }

  get size(): number {
    return this.count;
  }

  clear(): this {
    this.root = emptyLeaf<T>();
    this.height = 1;
    this.count = 0;
    return this;
  }

  insert(item: T): this {
    const path: Node<T>[] = [this.root];
    let node: Node<T> = this.root;
    while (!node.leaf) {
      node = this.chooseSubtree(item, node);
      path.push(node);
    }
    node.items.push(item);
    for (const visited of path) extend(visited, item);
    this.count += 1;
    this.splitUp(path);
    return this;
  }

  /** Inserts many items. Into an empty tree they are packed in bulk; otherwise the tree is rebuilt. */
  load(items: readonly T[]): this {
    if (items.length === 0) return this;
    if (items.length < this.minEntries) {
      for (const item of items) this.insert(item);
      return this;
    }
    const all = this.count === 0 ? [...items] : [...this.all(), ...items];
    this.root = this.pack(all);
    this.count = all.length;
    this.height = this.heightFor(all.length);
    return this;
  }

  /**
   * Removes an item: the first one equal by `eq` (default `===`) whose box the tree can reach
   * through `item`'s box. Returns whether something was removed.
   */
  remove(item: T, eq?: (a: T, b: T) => boolean): boolean {
    const same = eq ?? ((a: T, b: T) => a === b);
    const removed = this.removeFrom(this.root, item, same);
    if (!removed) return false;
    this.count -= 1;
    while (!this.root.leaf && this.root.nodes.length === 1) {
      const only = this.root.nodes[0];
      if (!only) break;
      this.root = only;
      this.height -= 1;
    }
    if (this.count === 0) this.clear();
    return true;
  }

  /** The items whose boxes intersect `box`. */
  search(box: Box): T[] {
    const result: T[] = [];
    if (!intersects(this.root, box)) return result;
    const stack: Node<T>[] = [this.root];
    for (let node = stack.pop(); node; node = stack.pop()) {
      if (node.leaf) {
        for (const item of node.items) if (intersects(item, box)) result.push(item);
      } else {
        for (const child of node.nodes) if (intersects(child, box)) stack.push(child);
      }
    }
    return result;
  }

  /** Whether any item's box intersects `box`. */
  collides(box: Box): boolean {
    if (!intersects(this.root, box)) return false;
    const stack: Node<T>[] = [this.root];
    for (let node = stack.pop(); node; node = stack.pop()) {
      if (node.leaf) {
        for (const item of node.items) if (intersects(item, box)) return true;
      } else {
        for (const child of node.nodes) if (intersects(child, box)) stack.push(child);
      }
    }
    return false;
  }

  all(): T[] {
    const result: T[] = [];
    const stack: Node<T>[] = [this.root];
    for (let node = stack.pop(); node; node = stack.pop()) {
      if (node.leaf) result.push(...node.items);
      else stack.push(...node.nodes);
    }
    return result;
  }

  /** The box around everything, or undefined when the tree is empty. */
  bounds(): Box | undefined {
    if (this.count === 0) return undefined;
    return {
      minX: this.root.minX,
      minY: this.root.minY,
      maxX: this.root.maxX,
      maxY: this.root.maxY,
    };
  }

  /** Structural problems of the tree (empty when sound); for tests. */
  checkInvariants(): string[] {
    const problems: string[] = [];
    let counted = 0;
    const visit = (node: Node<T>, depth: number): number => {
      const entries = entriesOf(node);
      if (entries.length > this.maxEntries) problems.push('node over capacity');
      if (this.count > 0 && entries.length === 0) problems.push('empty node');
      const box = boxOf(entries, 0, entries.length);
      if (
        entries.length > 0 &&
        (box.minX !== node.minX ||
          box.minY !== node.minY ||
          box.maxX !== node.maxX ||
          box.maxY !== node.maxY)
      ) {
        problems.push('node box is not tight');
      }
      if (node.leaf) {
        counted += node.items.length;
        return depth;
      }
      const depths = node.nodes.map((child) => visit(child, depth + 1));
      if (new Set(depths).size > 1) problems.push('leaves at different depths');
      return depths[0] ?? depth;
    };
    const leafDepth = visit(this.root, 1);
    if (this.count > 0 && leafDepth !== this.height) problems.push('height is wrong');
    if (counted !== this.count) problems.push('size is wrong');
    return problems;
  }

  private chooseSubtree(item: Box, node: InnerNode<T>): Node<T> {
    let best: Node<T> | undefined;
    let bestEnlargement = Infinity;
    let bestArea = Infinity;
    for (const child of node.nodes) {
      const childArea = area(child);
      const enlargement = enlargedArea(item, child) - childArea;
      if (
        enlargement < bestEnlargement ||
        (enlargement === bestEnlargement && childArea < bestArea)
      ) {
        best = child;
        bestEnlargement = enlargement;
        bestArea = childArea;
      }
    }
    return best ?? node.nodes[0] ?? emptyLeaf<T>();
  }

  private splitUp(path: Node<T>[]): void {
    for (let level = path.length - 1; level >= 0; level -= 1) {
      const node = path[level];
      if (!node || entriesOf(node).length <= this.maxEntries) return;
      const sibling = this.split(node);
      const parent = path[level - 1];
      if (parent && !parent.leaf) {
        parent.nodes.push(sibling);
      } else {
        const root: InnerNode<T> = {
          leaf: false,
          nodes: [node, sibling],
          minX: Infinity,
          minY: Infinity,
          maxX: -Infinity,
          maxY: -Infinity,
        };
        recalc(root);
        this.root = root;
        this.height += 1;
      }
    }
  }

  // Keeps the first half in `node` and returns the second half as a new sibling.
  private split(node: Node<T>): Node<T> {
    if (node.leaf) {
      const [keep, move] = splitEntries(node.items, this.minEntries);
      node.items = keep;
      recalc(node);
      const sibling: LeafNode<T> = { ...emptyLeaf<T>(), items: move };
      recalc(sibling);
      return sibling;
    }
    const [keep, move] = splitEntries(node.nodes, this.minEntries);
    node.nodes = keep;
    recalc(node);
    const sibling: InnerNode<T> = {
      leaf: false,
      nodes: move,
      minX: Infinity,
      minY: Infinity,
      maxX: -Infinity,
      maxY: -Infinity,
    };
    recalc(sibling);
    return sibling;
  }

  private removeFrom(node: Node<T>, item: T, same: (a: T, b: T) => boolean): boolean {
    if (!contains(node, item)) return false;
    if (node.leaf) {
      const index = node.items.findIndex((candidate) => same(candidate, item));
      if (index < 0) return false;
      node.items.splice(index, 1);
      recalc(node);
      return true;
    }
    for (let i = 0; i < node.nodes.length; i += 1) {
      const child = node.nodes[i];
      if (!child || !this.removeFrom(child, item, same)) continue;
      if (entriesOf(child).length === 0) node.nodes.splice(i, 1);
      recalc(node);
      return true;
    }
    return false;
  }

  private heightFor(count: number): number {
    let height = 1;
    let capacity = this.maxEntries;
    while (capacity < count) {
      capacity *= this.maxEntries;
      height += 1;
    }
    return height;
  }

  // Sort-tile packing: for a tree of `height` levels, a subtree of height h holds up to
  // maxEntries^h items; the items are cut into vertical slices by x, each slice into runs by y.
  private pack(items: T[]): Node<T> {
    return this.packLevel(items, this.heightFor(items.length));
  }

  private packLevel(items: T[], height: number): Node<T> {
    if (height === 1) {
      const leaf: LeafNode<T> = { ...emptyLeaf<T>(), items: [...items] };
      recalc(leaf);
      return leaf;
    }
    const subtreeCapacity = this.maxEntries ** (height - 1);
    const childCount = Math.ceil(items.length / subtreeCapacity);
    const slices = Math.ceil(Math.sqrt(childCount));
    // Slices hold whole subtrees, so a node never gets more than maxEntries children.
    const sliceSize = Math.ceil(childCount / slices) * subtreeCapacity;
    const byX = [...items].sort((a, b) => a.minX + a.maxX - (b.minX + b.maxX));
    const nodes: Node<T>[] = [];
    for (let start = 0; start < byX.length; start += sliceSize) {
      const slice = byX
        .slice(start, start + sliceSize)
        .sort((a, b) => a.minY + a.maxY - (b.minY + b.maxY));
      for (let run = 0; run < slice.length; run += subtreeCapacity) {
        nodes.push(this.packLevel(slice.slice(run, run + subtreeCapacity), height - 1));
      }
    }
    const inner: InnerNode<T> = {
      leaf: false,
      nodes,
      minX: Infinity,
      minY: Infinity,
      maxX: -Infinity,
      maxY: -Infinity,
    };
    recalc(inner);
    return inner;
  }
}
