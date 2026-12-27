import { Pill } from '@wrapt/ui';
import type { Badge } from './format';

/** The mockup's connection pill: `reauth` and `err` are coloured text on a dot. */
export function StatusPill({ badge }: { badge: Badge }) {
  switch (badge.tone) {
    case 'reauth':
      return (
        <Pill variant="idle" className="text-warn-ink">
          {badge.label}
        </Pill>
      );
    case 'err':
      return (
        <Pill variant="neutral" className="text-bad-ink">
          <span aria-hidden="true" className="size-1.5 rounded-full bg-bad" />
          {badge.label}
        </Pill>
      );
    default:
      return <Pill variant={badge.tone}>{badge.label}</Pill>;
  }
}
