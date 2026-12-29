import { useId, type ReactNode } from 'react';

/** The mockup's `.eyebrow`: 11 px, 500, uppercase, `--fg-3`. */
export const EYEBROW = 'text-2xs font-medium tracking-eyebrow text-fg-3 uppercase';

/** The mockup's `.dsec`: an eyebrow heading over its content, 8 px apart. */
export function Dsec({
  title,
  children,
  className,
}: {
  title: string;
  children: ReactNode;
  className?: string;
}) {
  const id = useId();
  return (
    <section aria-labelledby={id} className={`flex flex-col gap-2 ${className ?? ''}`.trim()}>
      <h3 id={id} className={`${EYEBROW} mb-px`}>
        {title}
      </h3>
      {children}
    </section>
  );
}
