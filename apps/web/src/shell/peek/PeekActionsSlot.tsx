import { createContext, useContext, type ReactNode } from 'react';
import { createPortal } from 'react-dom';

/** The header element of the open peek; `undefined` outside a drawer that has one. */
export const PeekActionsTarget = createContext<HTMLElement | null | undefined>(undefined);

/**
 * A peek's own menu, drawn in the drawer header between *Copy link* and *Close* (a `rail` peek,
 * `RefSpec.peekLayout`). Rendered without the drawer (a story, a test), it stays where it is.
 */
export function PeekActionsSlot({ children }: { children: ReactNode }) {
  const target = useContext(PeekActionsTarget);
  if (target === undefined) return children;
  return target ? createPortal(children, target) : null;
}
