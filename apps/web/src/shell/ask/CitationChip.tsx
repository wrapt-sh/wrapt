import { Icon } from '@wrapt/ui';
import { Suspense, type ReactNode } from 'react';
import { useReadableRef } from '@/shell/editor/TitledEntityChip';
import { EntityChip } from '@/shell/entity/EntityChip';
import { iconFor } from '@/shell/frame/icons';
import { refOwner } from '@/shell/home/launch-modes';
import { useShellServices } from '@/shell/services';

/** The kinds the mockup's chip names by key (`chip()` in mockup/app.js: tasks and A/B tests). */
const KEYED_KINDS: ReadonlySet<string> = new Set(['task', 'experiment']);

/**
 * A ref the answer cites, as the mockup's `chip(ref, short)` draws it (mockup/app.js; owner
 * decision of 2026-12-11 on HL6's baselines):
 * - the icon is the module's, except a task's, which is its status glyph;
 * - keyed kinds (tasks, A/B tests) show their key, and in full form their title too
 *   ("AB-14 Pricing page: …"); in short form (inline in the answer) the key alone;
 * - any other kind (a meeting, a note, a company, a thread, a loop) shows its title alone;
 * - the tooltip is "KEY · title" for keyed kinds and the title for the rest.
 *
 * The title comes from the person's own resolution at display time (ADR-0129: every read re-checks
 * access). A ref that does not resolve for them shows its key, with no title, whatever its kind.
 */
export function CitationChip({ refId, short = false }: { refId: string; short?: boolean }) {
  const { registry } = useShellServices();
  const readable = useReadableRef(refId);
  const owner = refOwner(registry, refId);
  const keyed = owner?.kind != null && KEYED_KINDS.has(owner.kind);
  const title = readable?.title;
  const prefix = /^([A-Z]{1,4})-/.exec(refId)?.[1];
  const spec = prefix === undefined ? undefined : registry.refSpecFor(prefix);

  const moduleIcon = iconFor(owner?.icon);
  const fallback: ReactNode = moduleIcon ? <Icon icon={moduleIcon} size={12} /> : null;
  let glyph: ReactNode = fallback;
  if (owner?.kind === 'task' && spec && readable) {
    const StatusIcon = spec.ChipIcon;
    glyph = (
      <Suspense fallback={fallback}>
        <StatusIcon status={readable.status} />
      </Suspense>
    );
  }

  return (
    <EntityChip
      refId={refId}
      // The mockup's `.chip`: Home's look rounds a source (`.lp-src .chip`, home.css).
      className="chip"
      title={title === undefined || (short && keyed) ? undefined : title}
      state={readable?.archived ? 'archived' : 'active'}
      showKey={keyed || title === undefined}
      tooltip={title === undefined ? refId : keyed ? `${refId} · ${title}` : title}
      icon={
        glyph ? (
          <span aria-hidden="true" className="inline-flex">
            {glyph}
          </span>
        ) : undefined
      }
    />
  );
}
