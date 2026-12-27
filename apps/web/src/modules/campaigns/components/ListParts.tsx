import type { ReactNode } from 'react';

/** The mockup's `.panel.tbl-wrap`: a bordered, rounded box that scrolls sideways. */
export function TablePanel({ children }: { children: ReactNode }) {
  return <div className="overflow-x-auto rounded-lg border border-line bg-surface">{children}</div>;
}

/** The mockup's `.tbl th`: 11.5 px, 500, `--fg-3`, a line under it. */
export const TH =
  'border-b border-line px-2.5 py-1.5 text-left text-[11.5px] font-medium whitespace-nowrap text-fg-3';
/** The mockup's `.tbl td`: 8 px by 10 px, a line under it except the last row. */
export const TD = 'border-b border-line px-2.5 py-2 align-middle group-last/row:border-b-0';
