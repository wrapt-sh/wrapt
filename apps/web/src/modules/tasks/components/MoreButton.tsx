import { Icon } from '@wrapt/ui';
import { ChevronDown } from 'lucide-react';
import type { ReactNode } from 'react';

/** Shows the rest of a cut text or list (mockup `.tv-more`). */
export function MoreButton({
  children,
  expanded,
  onClick,
}: {
  children: ReactNode;
  /** A text that can be cut again; a list that only grows leaves it out. */
  expanded?: boolean;
  onClick: () => void;
}) {
  return (
    <button
      type="button"
      {...(expanded === undefined ? {} : { 'aria-expanded': expanded })}
      className="-ml-1.5 inline-flex h-6.5 items-center gap-1 self-start rounded-md px-1.5 text-[12.5px] text-fg-2 hover:bg-hover hover:text-fg max-md:h-11"
      onClick={onClick}
    >
      {children}
      <Icon icon={ChevronDown} size={12} className={expanded ? 'rotate-180' : undefined} />
    </button>
  );
}
