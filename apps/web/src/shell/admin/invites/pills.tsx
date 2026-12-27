import { Pill } from '@wrapt/ui';
import type { ReactNode } from 'react';

/** The mockup's `.pill.ob-bad`: bad-coloured text on a bad dot. */
export function BadPill({ children }: { children: ReactNode }) {
  return (
    <Pill variant="neutral" className="text-bad-ink">
      <span aria-hidden="true" className="size-1.5 rounded-full bg-bad" />
      {children}
    </Pill>
  );
}

/** The mockup's `.pill.reauth`: warn-coloured text on a warn dot. */
export function WarnPill({ children }: { children: ReactNode }) {
  return (
    <Pill variant="idle" className="text-warn-ink">
      {children}
    </Pill>
  );
}
