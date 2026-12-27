import { Button } from '@wrapt/ui';
import { useRouterState } from '@tanstack/react-router';
import type { ReactNode } from 'react';
import { RefStateView } from '@/shell/refs/RefStateView';
import { unavailableRef } from '@/shell/refs/types';
import { ButtonLink } from './ButtonLink';

/** The page: its heading, one line and the way Home. */
function NotFoundView({ home }: { home: ReactNode }) {
  return (
    <section aria-labelledby="not-found-heading" className="flex flex-col items-start gap-3 p-6">
      <h2 id="not-found-heading" className="text-xl font-semibold">
        Page not found
      </h2>
      <p className="text-md text-fg-2">There is nothing at this address.</p>
      {home}
    </section>
  );
}

export function NotFound() {
  const pathname = useRouterState({ select: (s) => s.location.pathname });
  // A `/r/` path the router cannot match (a malformed percent escape) reads as any other
  // unresolvable ref: "Not found" (SHL-FR-21).
  if (pathname === '/r' || pathname.startsWith('/r/')) {
    return <RefStateView resolved={unavailableRef('')} />;
  }
  return <NotFoundView home={<ButtonLink to="/">Go to Home</ButtonLink>} />;
}

/** The same page where there is no router (the pages served before sign-in): Home is a plain link. */
export function PlainNotFound() {
  return (
    <NotFoundView
      home={
        <Button
          nativeButton={false}
          // eslint-disable-next-line jsx-a11y/anchor-has-content -- the Button renders the children
          render={<a href="/" />}
        >
          Go to Home
        </Button>
      }
    />
  );
}
