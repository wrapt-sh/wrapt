import { useSyncExternalStore } from 'react';
import { Cell } from '../canvas/board-ui';

/** Whether the version history panel is open (the board menu opens it). */
export const versionsOpen = new Cell<boolean>(false);

export function openVersions(): void {
  versionsOpen.set(true);
}

export function closeVersions(): void {
  versionsOpen.set(false);
}

export function useVersionsOpen(): boolean {
  return useSyncExternalStore(versionsOpen.subscribe, versionsOpen.get, versionsOpen.get);
}
