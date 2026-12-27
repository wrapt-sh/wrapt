import { cn } from '@wrapt/ui';
import type { ReactNode } from 'react';
import { EntityLink } from './EntityLink';

export type EntityChipState = 'active' | 'archived' | 'deleted' | 'restricted' | 'unavailable';

export interface EntityChipProps {
  /** The ref text, for example `T-205`. */
  refId: string;
  /** The entity's title, from whoever fetched it. Never shown for `restricted` and `deleted`. */
  title?: string | undefined;
  /** Default `active`. */
  state?: EntityChipState | undefined;
  /** An icon before the text; decorative. */
  icon?: ReactNode;
  /**
   * Whether an `active` or `archived` chip shows its key (default `true`). The mockup's chip names
   * only keyed kinds by key (tasks, A/B tests); with `false` and a title, the title stands alone.
   * Without a title the key is always shown.
   */
  showKey?: boolean | undefined;
  /** The native tooltip (`title` attribute), as the mockup's chip has ("T-224 · Extend …"). */
  tooltip?: string | undefined;
  className?: string | undefined;
}

const CHIP =
  'inline-flex h-5.5 max-w-full items-center gap-1.5 rounded-md border border-line-2 bg-surface px-1.75 align-middle text-sm leading-none whitespace-nowrap text-fg hover:bg-hover';

/**
 * A reference as a chip (SHL-FR-20, SHL-FR-21). Minimal: the data arrives as props and nothing is
 * fetched (ADR-0021 adds that). The words follow PRD-00 exactly: "C-41 · no access",
 * "T-12 · deleted", "Not found", "T-205 Comment sorting"; an archived entity carries a marker.
 * Restricted, deleted and unavailable chips never show a title, and an unavailable one does not
 * echo the ref either.
 */
export function EntityChip({
  refId,
  title,
  state = 'active',
  icon,
  showKey = true,
  tooltip,
  className,
}: EntityChipProps) {
  let label: ReactNode;
  switch (state) {
    case 'restricted':
      label = `${refId} · no access`;
      break;
    case 'deleted':
      label = `${refId} · deleted`;
      break;
    case 'unavailable':
      label = 'Not found';
      break;
    case 'active':
    case 'archived':
      label = (
        <>
          {showKey || !title ? (
            <span className="font-medium text-fg-2 tabular-nums">{refId}</span>
          ) : null}
          {title && (
            <>
              {showKey ? ' ' : null}
              <span className="max-w-65 truncate">{title}</span>
            </>
          )}
          {state === 'archived' && (
            <>
              {' '}
              <span className="text-fg-2">archived</span>
            </>
          )}
        </>
      );
      break;
  }
  return (
    <EntityLink
      refId={refId}
      className={cn(CHIP, className)}
      {...(tooltip === undefined ? {} : { title: tooltip })}
    >
      {icon && <span className="inline-flex shrink-0 text-fg-3">{icon}</span>}
      {label}
    </EntityLink>
  );
}
