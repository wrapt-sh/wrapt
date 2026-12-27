import type { ReactNode } from 'react';

/**
 * A shell-owned screen that is not built yet: a note under the frame's view bar, which owns the
 * `h1` (one per view).
 */
export function PlaceholderPage({ children }: { children?: ReactNode }) {
  return (
    <div className="flex flex-col gap-2 px-4 py-6 text-md text-fg-2">
      {children ?? <p>Nothing here yet.</p>}
    </div>
  );
}
