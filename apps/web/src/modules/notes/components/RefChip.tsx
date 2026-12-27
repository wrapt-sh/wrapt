import { Icon } from '@wrapt/ui';
import {
  FileText,
  FlaskConical,
  RefreshCw,
  SquareCheck,
  SquareTerminal,
  Users,
  Video,
} from 'lucide-react';
import { EntityChip, type EntityChipProps } from '@/shell/sdk';

/** The mockup's `KIND_ICON`, by the ref's prefix (`refKind` in mockup/app.js). */
function kindIcon(ref: string) {
  if (ref.startsWith('TH-')) return SquareTerminal;
  if (ref.startsWith('AB-')) return FlaskConical;
  if (ref.startsWith('T-')) return SquareCheck;
  if (ref.startsWith('M-')) return Video;
  if (ref.startsWith('N-')) return FileText;
  if (ref.startsWith('C-')) return Users;
  if (ref.startsWith('L-')) return RefreshCw;
  return null;
}

// The mockup's `.chip` (styles.css 230 to 239): 22 px, 12 px text, a 12 px faint icon, the key in
// 11 px/500 mono and the title cut at 260 px. `.page-meta .chip` sits on `--sunken`, no border.
const CHIP =
  'gap-[5px] rounded-sm px-[7px] text-[12px] [&_.tabular-nums]:font-mono [&_.tabular-nums]:text-[11px]';
const QUIET = 'border-transparent bg-sunken shadow-none hover:bg-hover';

/**
 * A reference as the mockup's chip: the kind's icon, the key and the title. `quiet` is the page
 * meta line's variant (sunken, no border).
 */
export function RefChip({
  refId,
  title,
  state,
  quiet = false,
}: Pick<EntityChipProps, 'refId' | 'title' | 'state'> & { quiet?: boolean }) {
  const glyph = kindIcon(refId);
  return (
    <EntityChip
      refId={refId}
      state={state}
      title={title}
      className={quiet ? `${CHIP} ${QUIET}` : CHIP}
      icon={glyph ? <Icon icon={glyph} size={12} /> : undefined}
    />
  );
}
