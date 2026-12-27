import type { ReactNode } from 'react';

/** The mockup's `.tag`: a small outlined label. */
export function Tag({ children }: { children: ReactNode }) {
  return (
    <span className="inline-flex h-5 items-center rounded-[5px] bg-sunken px-2 text-[12px] text-fg-2 shadow-[inset_0_0_0_1px_var(--line)]">
      {children}
    </span>
  );
}

/** The mockup's `.eyebrow`: a small upper-case heading. */
export function Eyebrow({ children }: { children: ReactNode }) {
  return (
    <div className="mb-1 text-[11px] font-medium tracking-[0.06em] text-fg-3 uppercase">
      {children}
    </div>
  );
}

/** The mockup's `.kv`: a grid of faint keys and their values. */
export function Kv({ children }: { children: ReactNode }) {
  return (
    <dl className="grid grid-cols-[130px_minmax(0,1fr)] items-center gap-x-3.5 gap-y-2 text-[12.5px]">
      {children}
    </dl>
  );
}

export function KvRow({ label, children }: { label: string; children: ReactNode }) {
  return (
    <>
      <dt className="text-fg-3">{label}</dt>
      <dd className="m-0 min-w-0">{children}</dd>
    </>
  );
}

/** The mockup's `.linkrow`: a bordered row; `warn` gives it the warning border. */
export function LinkRow({ children, warn }: { children: ReactNode; warn?: boolean }) {
  return (
    <div
      className={`flex min-w-0 flex-wrap items-center gap-2 rounded-[7px] border px-2.5 py-[7px] text-[12.5px] ${warn ? 'border-warn' : 'border-line'}`}
    >
      {children}
    </div>
  );
}
