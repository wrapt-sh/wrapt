import { Pill } from '@wrapt/ui';
import { useRouter } from '@tanstack/react-router';
import type { ReactNode } from 'react';
import { statusPill } from '../../import-model';
import { pillStyleOf } from './import-format';

const LINK = 'text-accent-ink hover:underline focus-visible:outline-2 focus-visible:outline-accent';

/**
 * A link into Admin (Plugins or Integrations). A real anchor, so it can be opened in a new tab;
 * a plain click goes through the router (no page load).
 */
export function AdminLink({
  section,
  children,
}: {
  section: 'plugins' | 'integrations';
  children: ReactNode;
}) {
  const router = useRouter();
  return (
    <a
      href={`/admin/${section}`}
      className={LINK}
      onClick={(event) => {
        if (event.button !== 0 || event.metaKey || event.ctrlKey || event.shiftKey) return;
        event.preventDefault();
        void router.navigate({ to: '/admin/$section', params: { section } } as never);
      }}
    >
      {children}
    </a>
  );
}

/** The status pill of an ad account or a card, from the model's words. */
export function StatusBadge({ status }: { status: string }) {
  const pill = statusPill(status);
  const { variant, className } = pillStyleOf(pill);
  return (
    <Pill variant={variant} className={className}>
      {pill.label}
    </Pill>
  );
}
