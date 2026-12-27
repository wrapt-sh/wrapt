import { Icon } from '@wrapt/ui';
import { FileText } from 'lucide-react';

/** A page's emoji, or the page icon (mockup `.pg-ic`). Decorative: the title stands beside it. */
export function PageIcon({ icon }: { icon: string | null }) {
  return (
    <span
      aria-hidden="true"
      className={`grid shrink-0 place-items-center text-[13px] leading-none text-fg-3 ${icon ? 'size-4' : 'size-3.5'}`}
    >
      {icon ? <span>{icon}</span> : <Icon icon={FileText} size={14} />}
    </span>
  );
}
