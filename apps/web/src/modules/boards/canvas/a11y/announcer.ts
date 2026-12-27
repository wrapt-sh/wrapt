import type { BoardItem, BoardStore, DocChange } from '@wrapt/board-engine';
import { kindName, withArticle } from './names';

/*
 * The live region's remote-change messages. Sync messages carry no per-edit attribution, so a
 * change is announced anonymously, by kind and count ("3 items moved", "A frame was deleted"); a
 * name is added only for a creation, where the item's `by` is its creator. Changes made in this
 * tab (local transactions, undo included) are never announced as remote. Messages are coalesced:
 * one announcement per window, however many transactions arrived in it.
 */

/** One announcement per second at most. */
export const COALESCE_MS = 1000;

export type ChangeKind = 'added' | 'deleted' | 'moved' | 'changed';

export interface ItemChange {
  kind: ChangeKind;
  /** The item kind as people name it. */
  item: string;
  /** The creator's id (`by`), used only to name a creation. */
  by: string;
}

function sameGeometry(a: BoardItem, b: BoardItem): boolean {
  return a.g.every((value, index) => value === b.g[index]);
}

function sameJson(a: unknown, b: unknown): boolean {
  return JSON.stringify(a) === JSON.stringify(b);
}

/** What changed between two snapshots of the document. */
export function diffSnapshots(
  before: ReadonlyMap<string, BoardItem>,
  after: ReadonlyMap<string, BoardItem>,
): Map<string, ItemChange> {
  const changes = new Map<string, ItemChange>();
  for (const [id, item] of after) {
    const old = before.get(id);
    if (!old) {
      changes.set(id, { kind: 'added', item: kindName(item), by: item.by });
    } else if (!sameGeometry(old, item)) {
      changes.set(id, { kind: 'moved', item: kindName(item), by: item.by });
    } else if (
      old.text !== item.text ||
      old.lock !== item.lock ||
      old.z !== item.z ||
      !sameJson(old.s, item.s) ||
      !sameJson(old.d, item.d) ||
      !sameJson(old.c, item.c)
    ) {
      changes.set(id, { kind: 'changed', item: kindName(item), by: item.by });
    }
  }
  for (const [id, item] of before) {
    if (!after.has(id)) changes.set(id, { kind: 'deleted', item: kindName(item), by: item.by });
  }
  return changes;
}

/** Folds later changes into the ones already waiting: an item added and deleted is no news. */
export function mergeChanges(
  pending: Map<string, ItemChange>,
  next: ReadonlyMap<string, ItemChange>,
): void {
  for (const [id, change] of next) {
    const earlier = pending.get(id);
    if (!earlier) {
      pending.set(id, change);
    } else if (change.kind === 'deleted') {
      if (earlier.kind === 'added') pending.delete(id);
      else pending.set(id, change);
    } else if (earlier.kind === 'changed' && change.kind === 'moved') {
      pending.set(id, change);
    }
    // Added, then moved or changed, is still an addition; moved, then changed, still a move.
  }
}

export type PersonName = (id: string) => string | undefined;

/** The one sentence for a set of changes; empty when there is none. */
export function describeChanges(
  changes: ReadonlyMap<string, ItemChange>,
  personName: PersonName = () => undefined,
): string {
  const groups: Record<ChangeKind, ItemChange[]> = {
    added: [],
    deleted: [],
    moved: [],
    changed: [],
  };
  for (const change of changes.values()) groups[change.kind].push(change);
  const sentences: string[] = [];

  const added = groups.added;
  if (added.length > 0) {
    const creators = new Set(added.map((change) => change.by));
    const [only] = [...creators];
    const name = creators.size === 1 && only !== undefined ? personName(only) : undefined;
    const by = name === undefined ? '' : ` by ${name}`;
    const first = added[0];
    sentences.push(
      added.length === 1 && first
        ? `${withArticle(first.item)} was added${by}`
        : `${String(added.length)} items were added${by}`,
    );
  }
  const phrase = (list: ItemChange[], single: string, many: string): void => {
    const first = list[0];
    if (!first) return;
    sentences.push(
      list.length === 1
        ? `${withArticle(first.item)} ${single}`
        : `${String(list.length)} items ${many}`,
    );
  };
  phrase(groups.deleted, 'was deleted', 'were deleted');
  phrase(groups.moved, 'was moved', 'moved');
  phrase(groups.changed, 'was changed', 'were changed');
  return sentences.join('. ');
}

export interface AnnouncerOptions {
  /** Receives each coalesced message. */
  emit: (message: string) => void;
  /** Resolves a creator's id to a person's name; unresolved creators are not named. */
  personName?: PersonName;
  windowMs?: number;
}

/** Watches the store for changes that arrive from other people and agents. */
export class RemoteChangeAnnouncer {
  private readonly store: BoardStore;
  private readonly options: AnnouncerOptions;
  private pending = new Map<string, ItemChange>();
  private timer: ReturnType<typeof setTimeout> | undefined;
  private off: (() => void) | undefined;

  constructor(store: BoardStore, options: AnnouncerOptions) {
    this.store = store;
    this.options = options;
  }

  private readonly onChange = (change: DocChange): void => {
    // A transaction of this tab (an edit, an undo) is the person's own doing, not news.
    if (change.local) return;
    // Only the items the transaction touched are compared, not the whole board.
    const before = new Map<string, BoardItem>();
    const after = new Map<string, BoardItem>();
    for (const [id, delta] of change.deltas) {
      if (delta.before) before.set(id, delta.before);
      if (delta.after) after.set(id, delta.after);
    }
    mergeChanges(this.pending, diffSnapshots(before, after));
    if (this.pending.size > 0 && this.timer === undefined) {
      this.timer = setTimeout(() => {
        this.flush();
      }, this.options.windowMs ?? COALESCE_MS);
    }
  };

  start(): void {
    if (this.off !== undefined) return;
    this.off = this.store.subscribeDoc(this.onChange);
  }

  stop(): void {
    if (this.off === undefined) return;
    this.off();
    this.off = undefined;
    clearTimeout(this.timer);
    this.timer = undefined;
    this.pending = new Map();
  }

  /** Says what is waiting, now. */
  flush(): void {
    clearTimeout(this.timer);
    this.timer = undefined;
    const message = describeChanges(this.pending, this.options.personName);
    this.pending = new Map();
    if (message !== '') this.options.emit(message);
  }
}
