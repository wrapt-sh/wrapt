import type { ReactNode } from 'react';

/** The mockup's `.pad` of a list page: 20 px above, 24 px at the sides, 32 px below. */
export function Page({ children }: { children: ReactNode }) {
  return <div className="flex flex-col gap-3 px-6 pt-5 pb-8">{children}</div>;
}

/** The mockup's `.panel.tbl-wrap`: a bordered, rounded box that scrolls sideways. */
export function Panel({ children }: { children: ReactNode }) {
  return <div className="overflow-x-auto rounded-lg border border-line bg-surface">{children}</div>;
}

/** The mockup's `.tbl th`: 11.5 px, 500, `--fg-3`, a line under it. */
export const TH =
  'border-b border-line px-2.5 py-1.5 text-left text-[11.5px] font-medium whitespace-nowrap text-fg-3';
/** The mockup's `.tbl td`: 8 px by 10 px, a line under it except the last row. */
export const TD = 'border-b border-line px-2.5 py-2 align-middle group-last/row:border-b-0';
