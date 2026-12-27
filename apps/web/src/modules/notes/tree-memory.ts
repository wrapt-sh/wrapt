import { useQueryClient } from '@tanstack/react-query';
import { useState } from 'react';
import { useCurrentUser, type CurrentUser } from '@/shell/sdk';
import { treeUiStoreFor, type TreeUiStore } from './tree-state';

/*
 * Which rows of the tree are open, remembered in this browser (plan notes-sidebar-library D3):
 * `localStorage['wrapt.notes.tree']` holds `{ user, open, closed }`, ids only. It follows the
 * client-side store rules of `apps/web/README.md`: never written for a guest, a value of another
 * user is dropped on read, and sign-out clears it (`LOCAL_STORE_KEYS` in `data/session.ts`).
 * Storage is a convenience: a blocked one reads as nothing.
 */

export const NOTES_TREE_KEY = 'wrapt.notes.tree';
/** The rows changed most recently are kept. */
export const MAX_REMEMBERED_ROWS = 500;

type Viewer = Pick<CurrentUser, 'id' | 'role'>;

/** Sections and spaces are open by default, pages closed (`buildRows`); only the rest is stored. */
const openByDefault = (id: string): boolean => id.startsWith('section:') || id.startsWith('space:');

const strings = (value: unknown): string[] =>
  Array.isArray(value) ? value.filter((v): v is string => typeof v === 'string') : [];

export function readTreeRows(user: Viewer): Map<string, boolean> {
  const rows = new Map<string, boolean>();
  if (user.role === 'guest') return rows;
  try {
    const raw = localStorage.getItem(NOTES_TREE_KEY);
    if (raw === null) return rows;
    const data = JSON.parse(raw) as { user?: unknown; open?: unknown; closed?: unknown };
    if (data.user !== user.id) {
      localStorage.removeItem(NOTES_TREE_KEY);
      return rows;
    }
    for (const id of strings(data.closed)) rows.set(id, false);
    for (const id of strings(data.open)) rows.set(id, true);
    return rows;
  } catch {
    return rows;
  }
}

export function writeTreeRows(user: Viewer, expansion: ReadonlyMap<string, boolean>): void {
  if (user.role === 'guest') return;
  const kept = [...expansion]
    .filter(([id, open]) => open !== openByDefault(id))
    .slice(-MAX_REMEMBERED_ROWS);
  const ids = (open: boolean) => kept.filter((row) => row[1] === open).map(([id]) => id);
  try {
    localStorage.setItem(
      NOTES_TREE_KEY,
      JSON.stringify({ user: user.id, open: ids(true), closed: ids(false) }),
    );
  } catch {
    // Losing the remembered rows must not break the tree.
  }
}

/** Whose rows each connected store holds. */
const owners = new WeakMap<TreeUiStore, Viewer>();

/** Reads the person's remembered rows into the store once, then writes every change of them. */
function remember(store: TreeUiStore, user: Viewer): void {
  const before = owners.get(store);
  if (before?.id === user.id) return;
  owners.set(store, user);
  const stored = readTreeRows(user);
  // Another person signed in on this page: the rows of the one before are not hers.
  if (stored.size > 0 || before) {
    store.update((previous) => ({
      ...previous,
      expansion: new Map(before ? stored : [...stored, ...previous.expansion]),
      ...(before ? { opened: new Map() } : {}),
    }));
  }
  if (before) return;
  let written = store.getSnapshot().expansion;
  store.subscribe(() => {
    const { expansion } = store.getSnapshot();
    const owner = owners.get(store);
    if (expansion === written || !owner) return;
    written = expansion;
    writeTreeRows(owner, expansion);
  });
}

/**
 * Connects the tree's store to this browser's memory. The Notes frame calls it before it reads the
 * store, so a space remembered as closed is never fetched; nothing listens to the store yet then.
 */
export function useTreeMemory(): void {
  const client = useQueryClient();
  const user = useCurrentUser();
  useState(() => {
    remember(treeUiStoreFor(client), user);
    return null;
  });
}
