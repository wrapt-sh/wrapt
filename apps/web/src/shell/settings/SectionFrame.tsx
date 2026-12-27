import type { ReactNode } from 'react';

/** The heading and lead of one Settings or Admin section; the view bar owns the `h1`. */
export function SectionFrame({
  title,
  lead,
  actions,
  children,
}: {
  title: string;
  lead?: ReactNode;
  actions?: ReactNode;
  children: ReactNode;
}) {
  return (
    <section aria-label={title} className="flex flex-col gap-4">
      <div className="flex flex-wrap items-start justify-between gap-3">
        <div className="flex flex-col gap-1">
          <h2 className="text-xl font-semibold">{title}</h2>
          {lead && <p className="max-w-prose text-md text-fg-2">{lead}</p>}
        </div>
        {actions}
      </div>
      {children}
    </section>
  );
}
