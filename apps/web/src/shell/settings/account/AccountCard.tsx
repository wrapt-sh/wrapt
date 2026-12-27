import type { ReactNode } from 'react';

/** A titled block of My account (mockup `.panel` with `.panel-h` and `.panel-b`). */
export function AccountCard({
  title,
  hint,
  children,
}: {
  title: string;
  /** The muted line on the right of the title. */
  hint?: ReactNode;
  children: ReactNode;
}) {
  return (
    <section aria-label={title} className="rounded-lg border border-line bg-surface">
      <header className="flex flex-wrap items-baseline justify-between gap-x-3 gap-y-1 border-b border-line px-4 py-3">
        <h3 className="text-md font-semibold">{title}</h3>
        {hint === undefined ? null : <span className="text-sm text-fg-2">{hint}</span>}
      </header>
      <div className="flex flex-col gap-3.5 p-4">{children}</div>
    </section>
  );
}
