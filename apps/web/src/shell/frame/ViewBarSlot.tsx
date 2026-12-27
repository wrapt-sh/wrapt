import { createContext, useContext, useMemo, useState, type ReactNode } from 'react';
import { createPortal } from 'react-dom';

interface ViewBarTargets {
  tabs: HTMLDivElement | null;
  end: HTMLDivElement | null;
  setTabs: (element: HTMLDivElement | null) => void;
  setEnd: (element: HTMLDivElement | null) => void;
}
const Targets = createContext<ViewBarTargets | null>(null);

/** Scoped to one frame: a screen cannot accidentally fill another frame's bar. */
export function ViewBarProvider({ children }: { children: ReactNode }) {
  const [tabs, setTabs] = useState<HTMLDivElement | null>(null);
  const [end, setEnd] = useState<HTMLDivElement | null>(null);
  const value = useMemo(() => ({ tabs, end, setTabs, setEnd }), [tabs, end]);
  return <Targets value={value}>{children}</Targets>;
}

export function ViewBarTarget({ placement }: { placement: 'tabs' | 'end' }) {
  const targets = useContext(Targets);
  return (
    <div
      ref={placement === 'tabs' ? targets?.setTabs : targets?.setEnd}
      data-view-bar={placement}
      className="flex shrink-0 items-center gap-3"
    />
  );
}

export interface ViewBarSlotProps {
  placement: 'tabs' | 'end';
  children: ReactNode;
}

/** Portal children append in mount order; React owns updates and unmount cleanup. */
export function ViewBarSlot({ placement, children }: ViewBarSlotProps) {
  const target = useContext(Targets)?.[placement];
  return target ? createPortal(children, target) : null;
}
