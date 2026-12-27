import { cn } from '@wrapt/ui';
import { Info } from 'lucide-react';
import type { ReactNode } from 'react';

/** The mockup's `.panel`: a heading line with an aside, then the body. */
export function Panel({
  title,
  aside,
  children,
}: {
  title: string;
  aside?: ReactNode;
  children: ReactNode;
}) {
  return (
    <section aria-label={title} className="min-w-0 rounded-lg border border-line bg-surface">
      <div className="flex flex-wrap items-center gap-2 px-3.5 pt-3 pb-2.5">
        <h3 className="text-base font-semibold">{title}</h3>
        <span className="flex-1" />
        {aside ? <span className="text-sm text-fg-3">{aside}</span> : null}
      </div>
      {children}
    </section>
  );
}

/** The mockup's `.panel-f`: the add row at the foot of a panel. */
export const PANEL_FOOT = 'flex flex-wrap items-center gap-2 border-t border-line px-3.5 py-2.5';

/** The mockup's `.settings-rows > .set-row`: a label with a faint hint, then the control. */
export function SetRow({
  label,
  hint,
  htmlFor,
  children,
}: {
  label: string;
  hint?: ReactNode;
  htmlFor?: string;
  children: ReactNode;
}) {
  return (
    <div className="flex flex-wrap items-center justify-between gap-x-4 gap-y-1.5 border-t border-line py-2.5 first:border-t-0">
      <div className="min-w-0">
        <label htmlFor={htmlFor} className="text-md">
          {label}
        </label>
        {hint ? <div className="text-sm text-fg-3">{hint}</div> : null}
      </div>
      <div className="min-w-0">{children}</div>
    </div>
  );
}

/** The mockup's `.conn-note`. */
export function ConnNote({ tone, children }: { tone?: 'warn'; children: ReactNode }) {
  return (
    <div
      className={cn(
        'flex items-start gap-2 rounded-[7px] px-3 py-[9px] text-[12.5px]',
        tone === 'warn' ? 'bg-[color-mix(in_oklab,var(--warn)_14%,var(--surface))]' : 'bg-sunken',
      )}
    >
      <Info
        aria-hidden="true"
        className={cn('mt-px size-3.5 flex-none', tone === 'warn' ? 'text-warn-ink' : 'text-fg-3')}
      />
      <span>{children}</span>
    </div>
  );
}

/** The mockup's `.tag`. */
export const TAG =
  'inline-flex h-5 items-center gap-1 rounded-sm bg-sunken px-2 font-mono text-2xs text-fg-2 shadow-[inset_0_0_0_1px_var(--line)]';

/** The mockup's `.select` and `.input`, for the native controls of these forms. */
export const SELECT_CLASS =
  'h-control rounded-sm border border-line-control bg-surface px-2 text-md text-fg outline-none focus-visible:border-accent focus-visible:[box-shadow:var(--ring-focus)] disabled:opacity-50';
export const TH = 'px-2.5 py-1.5 font-medium whitespace-nowrap';

/** A failed write, under the control that made it. */
export function ErrorLine({ children }: { children: ReactNode }) {
  if (children === undefined || children === null || children === '') return null;
  return (
    <p role="alert" className="text-sm text-bad-ink">
      {children}
    </p>
  );
}
