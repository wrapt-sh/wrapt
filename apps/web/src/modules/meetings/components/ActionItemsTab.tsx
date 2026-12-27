import { Button } from '@wrapt/ui';
import type { MeetingWrites } from '../hooks/useMeetingWrites';
import type { ListKeep } from '../search-params';
import type { MeetingDetail } from '../types';
import { ActionItemRow } from './ActionItemRow';

/**
 * The Action items tab (mockup `meetingActions`): "N of M are tasks" (M leaves out what was
 * dismissed or replaced), "Accept all" for the meeting owner while a suggestion waits, and a row
 * per item. The dismissed ones stay, muted, at the end.
 */
export function ActionItemsTab({
  meeting,
  writes,
  keep,
}: {
  meeting: MeetingDetail;
  writes: MeetingWrites;
  keep: ListKeep;
}) {
  const live = meeting.action_items.filter(
    (i) => i.state !== 'dismissed' && i.state !== 'superseded',
  );
  const tasks = live.filter((i) => i.state === 'accepted').length;
  const items = [
    ...live,
    ...meeting.action_items.filter((i) => i.state === 'dismissed' || i.state === 'superseded'),
  ];
  const waiting = meeting.action_items.some((i) => i.state === 'suggested');
  return (
    <section aria-label="Action items list" className="flex flex-col gap-2.5">
      <div className="flex items-center gap-2">
        <span className="text-fg-3">
          {tasks} of {live.length} are tasks
        </span>
        <span className="flex-1" />
        {waiting && meeting.capabilities.owner && (
          <Button
            size="sm"
            disabled={writes.pending}
            onClick={() => {
              void writes.acceptAll();
            }}
          >
            Accept all
          </Button>
        )}
      </div>
      {items.length > 0 ? (
        <ul
          aria-label="Action items"
          className="flex flex-col rounded-md border border-line bg-surface shadow-sm"
        >
          {items.map((item) => (
            <ActionItemRow
              key={item.id}
              item={item}
              meetingKey={meeting.key}
              isPrivate={meeting.private}
              keep={keep}
            />
          ))}
        </ul>
      ) : (
        <p className="text-md text-fg-3">No action items.</p>
      )}
    </section>
  );
}
