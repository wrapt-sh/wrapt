import type { ReactNode } from 'react';
import { cn } from '../../lib/cn';

/** Text and shape make changes readable without relying on colour. */
export function ChangeMark({
  kind,
  children,
  showSign = false,
  focusable = false,
}: {
  kind: 'added' | 'removed';
  children: ReactNode;
  showSign?: boolean;
  focusable?: boolean;
}) {
  const Tag = kind === 'removed' ? 'del' : 'ins';
  return (
    <Tag
      {...(focusable ? { tabIndex: -1 } : {})}
      className={cn(
        'rounded-xs decoration-1 underline-offset-2',
        kind === 'removed' ? 'text-bad-ink line-through' : 'text-good-ink underline',
      )}
    >
      <span className="sr-only">{kind === 'removed' ? 'removed: ' : 'added: '}</span>
      {showSign ? <span aria-hidden="true">{kind === 'removed' ? '− ' : '+ '}</span> : null}
      {children}
    </Tag>
  );
}
