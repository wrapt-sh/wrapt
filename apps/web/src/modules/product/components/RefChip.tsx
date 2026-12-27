import { Icon } from '@wrapt/ui';
import {
  FileText,
  FlaskConical,
  RefreshCw,
  SquareCheck,
  SquareTerminal,
  Video,
} from 'lucide-react';
import { EntityChip } from '@/shell/sdk';

const ICONS = [
  ['TH-', SquareTerminal],
  ['T-', SquareCheck],
  ['AB-', FlaskConical],
  ['M-', Video],
  ['N-', FileText],
  ['L-', RefreshCw],
] as const;

/**
 * A reference as the mockup's short chip (`chip(ref, true)`): the kind's icon and the key. The
 * label of the change sits next to it, so the title is not repeated; the shell resolves the
 * entity (and its name) when the chip is opened.
 */
export function RefChip({ refId }: { refId: string }) {
  const glyph = ICONS.find(([prefix]) => refId.startsWith(prefix))?.[1];
  return <EntityChip refId={refId} icon={glyph ? <Icon icon={glyph} size={12} /> : undefined} />;
}
