import { cn } from '@wrapt/ui';
import type { ReactNode } from 'react';
import type { TableWindowTableProps } from '@/shell/sdk';

/** The mockup's `.panel`: a bordered, rounded surface with a header row (`.panel-h`) and a body. */
export function Panel({
  title,
  note,
  actions,
  children,
  className,
}: {
  title: string;
  /** The faint note after the title (`.panel-h .faint`). */
  note?: string;
  actions?: ReactNode;
  children: ReactNode;
  className?: string;
}) {
  return (
    <section
      aria-label={title}
      className={cn('min-w-0 rounded-lg border border-line bg-surface', className)}
    >
      <div className="flex items-center gap-2 px-3.5 pt-3 pb-2.5">
        <h3 className="text-[13px] font-semibold">{title}</h3>
        <span className="flex-1" />
        {note ? <span className="text-fg-3">{note}</span> : null}
        {actions}
      </div>
      <div className="px-3.5 pb-3.5">{children}</div>
    </section>
  );
}

/** The mockup's `.tbl th`: 11.5 px, 500, `--fg-3`, a line under it. */
export const TH =
  'border-b border-line px-2.5 py-1.5 text-left text-[11.5px] font-medium whitespace-nowrap text-fg-3';
/** The mockup's `.tbl td`: 8 px by 10 px, a line under it except the last row. */
export const TD = 'border-b border-line px-2.5 py-2 align-middle group-last/row:border-b-0';
/** `.tbl .r`: right-aligned, tabular figures. */
export const R = 'text-right tabular-nums';

/** `.tbl-wrap > .tbl`: a horizontally scrollable table at the mockup's 12.5 px. */
export function Table({
  children,
  tableProps,
}: {
  children: ReactNode;
  /** The windowing attributes of a long table (`useTableWindow().tableProps()`). */
  tableProps?: TableWindowTableProps;
}) {
  return (
    <div className="overflow-x-auto">
      <table {...tableProps} className="w-full border-collapse text-[12.5px]">
        {children}
      </table>
    </div>
  );
}
