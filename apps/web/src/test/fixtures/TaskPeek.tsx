import { EntityLink } from '@/shell/entity/EntityLink';
import type { RefComponentProps } from '@/shell/sdk';

/**
 * A fixture module `Peek` for tasks (plan 4.10): it links to other refs, so tests can navigate
 * inside a peek (SHL-FR-23: a click replaces the peek, it never stacks entries).
 */
export function TaskPeek({ refId }: RefComponentProps) {
  return (
    <section aria-label="Related items" className="flex flex-col gap-2">
      <p className="text-md text-fg-2">Task peek for {refId}. Related:</p>
      <ul className="flex flex-col gap-1 text-md">
        <li>
          <EntityLink refId="T-226" className="text-accent-ink underline">
            Task T-226
          </EntityLink>
        </li>
        <li>
          <EntityLink refId="N-1" className="text-accent-ink underline">
            Note N-1
          </EntityLink>
        </li>
        <li>
          <EntityLink refId="L-3/run-42" className="text-accent-ink underline">
            Loop run L-3/run-42
          </EntityLink>
        </li>
      </ul>
    </section>
  );
}
