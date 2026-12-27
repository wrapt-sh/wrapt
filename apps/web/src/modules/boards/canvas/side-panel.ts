import { useEffect, useSyncExternalStore } from 'react';
import { Cell } from './board-ui';

/** Widths of the floating right-hand panels, in px; the minimap steps aside by the open one's. */
export const COMMENTS_PANEL_WIDTH = 320;
export const VERSIONS_PANEL_WIDTH = 340;

/** The width of the right-hand panel that is open now (0 when none): what the minimap clears. */
export const sidePanelInset = new Cell<number>(0);

const registered = new Map<symbol, number>();

/** A panel calls this while mounted; the inset is the widest registered panel, so a panel that
 * closes never clears the width of one that just opened. */
export function useSidePanelInset(width: number): void {
  useEffect(() => {
    if (width <= 0) return;
    const id = Symbol('side-panel');
    registered.set(id, width);
    sidePanelInset.set(Math.max(...registered.values()));
    return () => {
      registered.delete(id);
      sidePanelInset.set(registered.size === 0 ? 0 : Math.max(...registered.values()));
    };
  }, [width]);
}

export function useSidePanelInsetValue(): number {
  return useSyncExternalStore(sidePanelInset.subscribe, sidePanelInset.get, sidePanelInset.get);
}
