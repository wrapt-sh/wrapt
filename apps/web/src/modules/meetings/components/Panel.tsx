import { useId, type ReactNode } from 'react';

/** The mockup's `.panel` with its `.panel-h` and `.panel-b`; the heading names the region. */
export function Panel({
  title,
  aside,
  children,
}: {
  title: string;
  aside?: ReactNode;
  children: ReactNode;
}) {
  const id = useId();
  return (
    <section
      aria-labelledby={id}
      className="min-w-0 rounded-md border border-line bg-surface shadow-sm"
    >
      <div className="flex items-center gap-2 px-3.5 pt-3 pb-2.5">
        <h2 id={id} className="text-[13px] font-semibold">
          {title}
        </h2>
        <span className="flex-1" />
        {aside}
      </div>
      <div className="px-3.5 pb-3.5">{children}</div>
    </section>
  );
}
