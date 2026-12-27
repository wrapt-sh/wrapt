import { Player } from '@wrapt/media/player';
import { Button } from '@wrapt/ui';
import type { Recording } from '../hooks/useRecording';
import type { MeetingDetail } from '../types';

/**
 * The Recording tab (mockup `meetingRecording`): the player of `@wrapt/media/player` with this
 * meeting's manifest, or the state the recording is in: being read, being prepared, not available.
 * The player (its media element) stays mounted while another tab shows (`hidden`).
 */
export function RecordingTab({
  meeting,
  recording,
  hidden,
}: {
  meeting: MeetingDetail;
  recording: Recording;
  hidden: boolean;
}) {
  const { media, parts, controller, gaps, chapters, copyLinkAt } = recording;
  const manifest = media.manifest;
  if (media.failed && !manifest) {
    return (
      <div role="alert" className="flex items-center gap-3 text-md text-fg-2">
        <span>The recording could not be loaded.</span>
        <Button size="sm" onClick={media.retry}>
          Retry
        </Button>
      </div>
    );
  }
  if (!manifest) {
    return (
      <p role="status" className="text-md text-fg-3">
        Loading recording…
      </p>
    );
  }
  if (!parts) {
    return (
      <p role="status" className="flex items-center gap-2 text-md text-fg-2">
        <span
          aria-hidden="true"
          className="size-1.5 shrink-0 animate-pulse rounded-full bg-good motion-reduce:animate-none"
        />
        The recording is being prepared
      </p>
    );
  }
  return (
    <Player
      controller={controller}
      parts={parts}
      gaps={gaps}
      chapters={chapters}
      title={meeting.title}
      participants={meeting.people.length}
      timelineUrl={manifest.timeline}
      hidden={hidden}
      onCopyLink={copyLinkAt}
    />
  );
}
