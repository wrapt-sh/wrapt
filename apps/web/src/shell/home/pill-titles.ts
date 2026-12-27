import type { RefResolver } from '@/shell/refs/types';
import type { LaunchPill } from '@/shell/sdk/manifest';

/**
 * Gives the pills of `refs` that have no title yet the title the person's own resolution answers
 * (plan E7, HL6; HL7). With `drop`, a pill whose ref the person cannot read is taken out, so the
 * box never sends a context the server would refuse (the ⌘J overlay's entity pill).
 */
export function fillPillTitles(
  resolver: RefResolver,
  refs: readonly string[],
  setPills: (update: (previous: readonly LaunchPill[]) => readonly LaunchPill[]) => void,
  { drop = false }: { drop?: boolean } = {},
): void {
  for (const ref of refs) {
    void Promise.resolve(resolver.resolve(ref))
      .then((resolved) => {
        const readable = resolved.state === 'active' || resolved.state === 'archived';
        if (!readable) {
          if (drop) setPills((previous) => previous.filter((p) => p.ref !== ref));
          return;
        }
        if (!resolved.title) return;
        const title = resolved.title;
        setPills((previous) =>
          previous.map((p) => (p.ref === ref && p.title === null ? { ...p, title } : p)),
        );
      })
      .catch(() => undefined);
  }
}
