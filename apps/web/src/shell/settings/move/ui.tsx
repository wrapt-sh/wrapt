import { cn } from '@wrapt/ui';
import { Info } from 'lucide-react';
import type { ReactNode } from 'react';

/** The mockup's `.conn-note` with its `warn` and `bad` tones; `bad` is announced as an alert. */
export function Note({
  tone,
  alert,
  children,
}: {
  tone?: 'warn' | 'bad' | undefined;
  /** Announce it as an alert (a warn note that asks for an action); `bad` always is one. */
  alert?: boolean;
  children: ReactNode;
}) {
  return (
    <div
      role={tone === 'bad' || alert === true ? 'alert' : 'status'}
      className={cn(
        'flex items-start gap-2 rounded-[7px] px-3 py-[9px] text-[12.5px]',
        tone === 'warn' && 'bg-[color-mix(in_oklab,var(--warn)_14%,var(--surface))]',
        tone === 'bad' && 'bg-[color-mix(in_oklab,var(--bad)_12%,var(--surface))]',
        tone === undefined && 'bg-sunken',
      )}
    >
      <Info
        aria-hidden="true"
        className={cn(
          'mt-px size-3.5 flex-none',
          tone === 'warn' && 'text-warn-ink',
          tone === 'bad' && 'text-bad-ink',
          tone === undefined && 'text-fg-3',
        )}
      />
      <span className="min-w-0 [overflow-wrap:anywhere]">{children}</span>
    </div>
  );
}

/** The mockup's `.ob-ic`: a bold tick or cross, green or red; the text next to it carries the meaning. */
export function Tick({ ok }: { ok: boolean }) {
  return (
    <span
      aria-hidden="true"
      className={`inline-block w-4 flex-none text-center font-bold ${ok ? 'text-good-ink' : 'text-bad-ink'}`}
    >
      {ok ? '\u2713' : '\u2715'}
    </span>
  );
}

/** A row of a list inside a card (mockup `.ob-row`): the body on the left, the actions right. */
export function Row({
  children,
  actions,
  below,
}: {
  children: ReactNode;
  actions?: ReactNode;
  below?: ReactNode;
}) {
  return (
    <div className="flex flex-wrap items-center gap-x-3 gap-y-2 border-b border-line py-2.5 last:border-b-0">
      <div className="flex min-w-[160px] flex-[1_1_220px] flex-col gap-0.5 text-[13px]">
        {children}
      </div>
      {actions === undefined ? null : (
        <div className="ml-auto flex flex-wrap items-center gap-2">{actions}</div>
      )}
      {below === undefined ? null : <div className="basis-full">{below}</div>}
    </div>
  );
}

/** A muted line of small print under a list. */
export function Fine({ children }: { children: ReactNode }) {
  return <p className="m-0 text-[12.5px] text-fg-2">{children}</p>;
}

export const DESTRUCTIVE =
  'border-bad bg-bad text-on-primary hover:border-bad hover:bg-bad disabled:opacity-50';

/**
 * The mockup's `.panel`: a bordered block with an optional header (title left, hint right) and a
 * body. `AccountCard` is the same block with a title always; the move page also has untitled ones.
 */
export function Panel({
  title,
  hint,
  children,
}: {
  title?: string;
  hint?: ReactNode;
  children: ReactNode;
}) {
  return (
    <section aria-label={title} className="rounded-lg border border-line bg-surface">
      {title === undefined ? null : (
        <header className="flex flex-wrap items-baseline justify-between gap-x-3 gap-y-1 border-b border-line px-4 py-3">
          <h3 className="text-md font-semibold">{title}</h3>
          {hint === undefined ? null : <span className="text-sm text-fg-2">{hint}</span>}
        </header>
      )}
      <div className="flex flex-col gap-3.5 p-4">{children}</div>
    </section>
  );
}
