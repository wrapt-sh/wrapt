import { RefStateView } from '../refs/RefStateView';
import type { ResolvedRef } from '../refs/types';

export interface PlaceholderPeekProps {
  resolved: ResolvedRef;
  /** The kind from `RefSpec.kind` (or the resolver's entity type for a prefix without a spec). */
  kind: string | undefined;
  /** The owning module's label, when known. */
  moduleLabel: string | undefined;
}

/**
 * The peek body until a module supplies its own `Peek` (SHL-FR-23): one placeholder for every
 * kind. The drawer's title already carries the resolver's headline, so the states of SHL-FR-21
 * (restricted, deleted, not found) render through `RefStateView` without repeating it.
 */
export function PlaceholderPeek({ resolved, kind, moduleLabel }: PlaceholderPeekProps) {
  if (resolved.state === 'active' || resolved.state === 'archived') {
    const what = kind ?? 'item';
    return (
      <div className="flex flex-col gap-2">
        {resolved.state === 'archived' && (
          <p className="text-md text-fg-2">This {what} is archived.</p>
        )}
        <p className="text-md text-fg-2">
          A compact view of this {what} arrives with{' '}
          {moduleLabel ? `the ${moduleLabel} module` : 'its module'}. Open the full page to see it.
        </p>
      </div>
    );
  }
  return <RefStateView resolved={resolved} level={3} headless />;
}
