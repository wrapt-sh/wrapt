import type { ReactNode } from 'react';

/**
 * A mockup `.panel` of an Admin section: a heading line with an aside (counts, a hint), then the
 * body. The section's page title is the Admin view bar's, so the panel's heading is the page's
 * only one (`mockup/views.js` `poolBody`, `projectsBody`, `threadSettingsBody`).
 */
export function AdminPanel({
  title,
  aside,
  children,
}: {
  title: string;
  aside?: ReactNode;
  children: ReactNode;
}) {
  return (
    <section aria-label={title} className="rounded-lg border border-line bg-surface">
      <div className="flex flex-wrap items-center gap-2 px-3.5 pt-3 pb-2.5">
        <h2 className="text-base font-semibold">{title}</h2>
        <span className="flex-1" />
        {aside}
      </div>
      {children}
    </section>
  );
}

/** The mockup's `.tbl` header cell. */
export const TH = 'px-2.5 py-1.5 font-medium whitespace-nowrap';
