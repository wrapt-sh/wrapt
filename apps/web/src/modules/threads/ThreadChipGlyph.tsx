import { Icon, StatusGlyph, type StatusGlyphProps } from '@wrapt/ui';
import { CircleAlert } from 'lucide-react';
import { pillLabel, statusPill } from './format';

const GLYPH: Record<string, StatusGlyphProps['status']> = {
  running: 'doing',
  provisioning: 'doing',
  resuming: 'doing',
  idle: 'todo',
  queued: 'backlog',
  suspended: 'backlog',
  done: 'done',
};

/** The chip's glyph: the thread status as a circle; a failure is the alert icon. */
export function ThreadStatusGlyph({ status, size = 12 }: { status: string | null; size?: number }) {
  const pill = statusPill(status);
  const label = pill ? pillLabel({ pill }) : 'Thread';
  if (status === 'failed')
    return <Icon icon={CircleAlert} size={size} label={label} className="text-bad" />;
  return <StatusGlyph status={GLYPH[status ?? ''] ?? 'backlog'} label={label} size={size} />;
}
