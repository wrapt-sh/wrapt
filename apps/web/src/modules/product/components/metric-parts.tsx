import { Icon, cn } from '@wrapt/ui';
import { BadgeCheck } from 'lucide-react';
import type { MetricStatus, MetricWarning } from '../types';
import { TAG } from './ChangesParts';

export const STATUS_TEXT: Record<MetricStatus, string> = {
  draft: 'Draft',
  certified: 'Certified',
  deprecated: 'Deprecated',
};

/** The certified badge of a metric (the Metrics tab's, `.cert`): an image with a name. */
export function CertifiedBadge({ className }: { className?: string }) {
  return (
    <span
      role="img"
      aria-label="Certified"
      className={cn('inline-flex text-accent-ink', className)}
    >
      <Icon icon={BadgeCheck} size={14} aria-hidden />
    </span>
  );
}

/** The status as the `.tag` of the mockup's tables. */
export const StatusTag = ({ status }: { status: MetricStatus }) => (
  <span className={TAG}>{STATUS_TEXT[status]}</span>
);

/** `v2 · certified v1` while a newer version waits for approval, else `v1`. */
export function versionText(current: number, certified: number | null | undefined): string {
  return certified != null && certified !== current
    ? `v${String(current)} · certified v${String(certified)}`
    : `v${String(current)}`;
}

/**
 * What to know before relying on a metric (PA-FR-13): a deprecated or blocked event it reads. The
 * server words each warning; nothing is shown when there are none.
 */
export function MetricWarnings({
  warnings,
  className,
}: {
  warnings: readonly MetricWarning[] | undefined;
  className?: string;
}) {
  if (!warnings || warnings.length === 0) return null;
  return (
    <ul
      aria-label="Warnings"
      className={cn(
        'm-0 flex list-none flex-col gap-1 rounded-sm bg-sunken px-2.5 py-1.5 text-sm text-warn-ink',
        className,
      )}
    >
      {warnings.map((w) => (
        <li key={`${w.code}-${w.event}`} data-code={w.code}>
          {w.message}
        </li>
      ))}
    </ul>
  );
}
