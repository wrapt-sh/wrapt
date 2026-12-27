import { Icon } from '@wrapt/ui';
import { Lock, Video } from 'lucide-react';
import type { ChipIconProps } from '@/shell/sdk';

/**
 * The chip's glyph: the video glyph of the mockup's Meetings, or a lock for a private meeting.
 * Upcoming and not-imported meetings are quieter than the ones with notes.
 */
export function MeetingChipIcon({ status }: ChipIconProps) {
  if (status === 'private') {
    return (
      <span data-status={status} className="inline-flex text-warn-ink">
        <Icon icon={Lock} size={12} />
      </span>
    );
  }
  const quiet = status === 'scheduled' || status === 'skipped' || status === 'cancelled';
  return (
    <span
      data-status={status ?? undefined}
      className={`inline-flex ${quiet ? 'text-fg-3' : 'text-fg-2'}`}
    >
      <Icon icon={Video} size={12} />
    </span>
  );
}
