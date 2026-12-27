import { Icon } from '@wrapt/ui';
import type { Info } from 'lucide-react';
import type { ReactNode } from 'react';

export const Mono = ({ children }: { children: ReactNode }) => (
  <span className="font-mono text-xs">{children}</span>
);
export const Faint = ({ children }: { children: ReactNode }) => (
  <span className="text-fg-2">{children}</span>
);

/** The mockup's `.conn-note`: a sunken line with an icon (`warn`: the warn tint); `alert` announces a refusal. */
export function Note({
  icon,
  alert,
  warn,
  children,
}: {
  icon: typeof Info;
  alert?: boolean;
  warn?: boolean;
  children: ReactNode;
}) {
  return (
    <div
      {...(alert ? { role: 'alert' } : {})}
      className={`flex items-start gap-2 rounded-[7px] px-3 py-2.25 text-[12.5px] ${warn ? 'bg-[color-mix(in_oklab,var(--warn)_14%,var(--surface))]' : 'bg-sunken'}`}
    >
      <Icon
        icon={icon}
        size={14}
        className={warn ? 'mt-px shrink-0 text-warn-ink' : 'mt-px shrink-0 text-fg-2'}
      />
      <span>{children}</span>
    </div>
  );
}

/** The drawer's key-value rows (mockup `.kv`). */
export function Kv({ rows }: { rows: [label: string, value: ReactNode][] }) {
  return (
    <dl className="grid grid-cols-[120px_minmax(0,1fr)] items-center gap-x-2.5 gap-y-1.25 text-sm">
      {rows.map(([label, value]) => (
        <div key={label} className="contents">
          <dt className="text-fg-2">{label}</dt>
          <dd className="min-w-0 break-words">{value}</dd>
        </div>
      ))}
    </dl>
  );
}
