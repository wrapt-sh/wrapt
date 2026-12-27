import { useId, type ReactNode } from 'react';

/** One pane section (mockup `.ctx h4`): an 11 px uppercase eyebrow, then the content. */
export function Section({ title, children }: { title: string; children: ReactNode }) {
  const id = useId();
  return (
    <section aria-labelledby={id}>
      <h3 id={id} className="mb-1.75 text-2xs font-medium tracking-[0.06em] text-fg-3 uppercase">
        {title}
      </h3>
      {children}
    </section>
  );
}

export const Faint = ({ children }: { children: ReactNode }) => (
  <span className="text-md text-fg-3">{children}</span>
);

/** "in_progress" becomes "In progress". */
export function humanize(text: string): string {
  const words = text.replace(/[_-]+/g, ' ').trim();
  return words.charAt(0).toUpperCase() + words.slice(1);
}

const CHIP_STATES = ['active', 'archived', 'deleted', 'restricted', 'unavailable'] as const;
export type ChipState = (typeof CHIP_STATES)[number];

/** The server's chip state as the SDK chip takes it (anything unknown reads as active). */
export const chipState = (state: string): ChipState =>
  (CHIP_STATES as readonly string[]).includes(state) ? (state as ChipState) : 'active';

/** Label and value rows (mockup `.kv`); `mono` sets a row in the monospace face. */
export function Kv({ rows }: { rows: [label: string, value: React.ReactNode, mono?: boolean][] }) {
  return (
    <dl className="grid grid-cols-[84px_minmax(0,1fr)] items-center gap-x-2.5 gap-y-1.25 text-sm">
      {rows.map(([label, value, mono]) => (
        <div key={label} className="contents">
          <dt className="text-fg-3">{label}</dt>
          <dd className={mono ? 'min-w-0 truncate font-mono text-xs' : 'min-w-0 truncate'}>
            {value}
          </dd>
        </div>
      ))}
    </dl>
  );
}
