import { Icon, cn } from '@wrapt/ui';
// Router context, not `@/shell/services` (see `links/Backlinks.tsx`: an import cycle).
import { useRouter } from '@tanstack/react-router';
import { Link2 } from 'lucide-react';
import type { ReactNode } from 'react';
import { iconFor } from '../frame/icons';
import { EntityLink } from './EntityLink';

/** A two-line row that is a link as a whole (mockup `.tv-lk`); its hover ground reaches 6 px out. */
export const LINK_ROW =
  '-mx-1.5 flex min-w-0 gap-2 rounded-md px-1.5 py-1.25 text-left text-fg outline-offset-0 hover:bg-hover hover:no-underline focus-visible:outline-2 focus-visible:outline-accent';

/** The content of a `LINK_ROW`: an icon, what the link is, then its name. Long text is cut. */
export function LinkRowText({
  icon,
  meta,
  title,
}: {
  icon: ReactNode;
  meta: ReactNode;
  title: ReactNode;
}) {
  return (
    <>
      <span className="mt-0.5 flex size-3.5 shrink-0 items-center justify-center text-fg-3">
        {icon}
      </span>
      <span className="flex min-w-0 flex-1 flex-col">
        <span className="truncate text-sm leading-4.25 text-fg-3">{meta}</span>{' '}
        <span className="truncate text-md leading-4.5">{title}</span>
      </span>
    </>
  );
}

/** A reference as a `LINK_ROW`, with the icon of the module that owns it. */
export function EntityRow({
  refId,
  meta,
  title,
  icon,
  className,
}: {
  refId: string;
  meta: string;
  title: ReactNode;
  /** In place of the module's icon (a task's status). */
  icon?: ReactNode;
  className?: string | undefined;
}) {
  const { registry } = useRouter().options.context.shell;
  const prefix = refId.slice(0, refId.indexOf('-'));
  const owner = registry.modules.find((m) => m.refs?.some((r) => r.prefix === prefix));
  return (
    <EntityLink refId={refId} className={cn(LINK_ROW, className)}>
      <LinkRowText
        icon={icon ?? <Icon icon={iconFor(owner?.icon) ?? Link2} size={14} />}
        meta={meta}
        title={title}
      />
    </EntityLink>
  );
}
