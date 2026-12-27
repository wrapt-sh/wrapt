import { Button } from '@wrapt/ui';
import type { ReactNode } from 'react';
import { ButtonLink } from '@/shell/frame/ButtonLink';

/**
 * The small states every shell list and form needs (PRD-00 section 6.3): loading, empty, error
 * with Retry, not found and no access. They stay until ADR-0022's data-view components exist.
 * Each is contained: it fills the panel it is in and never takes over the page.
 */

export function LoadingState({ label = 'Loading' }: { label?: string }) {
  return (
    <div role="status" className="flex items-center gap-2 px-1 py-4 text-md text-fg-2">
      <span
        aria-hidden="true"
        className="size-3 animate-pulse rounded-full bg-line-2 motion-reduce:animate-none"
      />
      {label}…
    </div>
  );
}

/** Why the list is empty and what to do next. */
export function EmptyState({
  title,
  children,
  action,
}: {
  title: string;
  children?: ReactNode;
  action?: ReactNode;
}) {
  return (
    <div className="flex flex-col items-start gap-2 rounded-md border border-dashed border-line-2 px-4 py-5">
      <p className="text-md font-medium text-fg">{title}</p>
      {children && <p className="text-md text-fg-2">{children}</p>}
      {action}
    </div>
  );
}

/** What failed, with Retry. */
export function ErrorState({
  title = "Couldn't load this",
  children = 'Check your connection and try again.',
  onRetry,
}: {
  title?: string;
  children?: ReactNode;
  onRetry?: () => void;
}) {
  return (
    <div
      role="alert"
      className="flex flex-col items-start gap-2 rounded-md border border-line-2 bg-sunken px-4 py-4"
    >
      <p className="text-md font-medium text-bad-ink">{title}</p>
      <p className="text-md text-fg-2">{children}</p>
      {onRetry && (
        <Button size="sm" onClick={onRetry}>
          Retry
        </Button>
      )}
    </div>
  );
}

/** A section or page that does not exist; contained in the layout around it. */
export function NotFoundState({
  title = 'Not found',
  children = 'There is nothing at this address.',
}: {
  title?: string;
  children?: ReactNode;
}) {
  return (
    <div className="flex flex-col items-start gap-2 px-1 py-4">
      <h2 className="text-xl font-semibold">{title}</h2>
      <p className="text-md text-fg-2">{children}</p>
      <ButtonLink to="/">Go to Home</ButtonLink>
    </div>
  );
}

/** The viewer's role cannot see this (for example Admin as a member or guest). */
export function NoAccessState({
  title = "You don't have access to this",
  children = 'Ask an admin if you need it.',
}: {
  title?: string;
  children?: ReactNode;
}) {
  return (
    <div className="flex flex-col items-start gap-2 px-4 py-6">
      <h2 className="text-xl font-semibold">{title}</h2>
      <p className="text-md text-fg-2">{children}</p>
      <ButtonLink to="/">Go to Home</ButtonLink>
    </div>
  );
}
