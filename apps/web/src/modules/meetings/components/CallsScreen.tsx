import { useQuery } from '@tanstack/react-query';
import { useRef } from 'react';
import { useFillViewport, useProjectSlug } from '@/shell/sdk';
import { meetingListQuery } from '../requests';
import type { ListKeep, MeetingSearch } from '../search-params';
import { CallsList } from './CallsList';
import { ConnectSource } from './ConnectSource';
import { MeetingPage } from './MeetingPage';

/**
 * The Calls screen (mockup `.meet`, D22): the list, the meeting and the details rail side by side,
 * 340 px | 1fr | 300 px. The mockup's breakpoints: at 1240 px the rail is 260 px wide, at 1040 px the
 * list is 300 px and the rail 240 px, at 860 px the three stack. The meeting opens in place, never
 * in a drawer. `/meetings` shows the most recent recorded call, as the mockup does.
 */
export function CallsScreen({
  meetingKey,
  search,
}: {
  /** The key in the URL; absent on `/meetings`. */
  meetingKey?: string | undefined;
  search: ListKeep & Pick<MeetingSearch, 'tab' | 't' | 'capture'>;
}) {
  const frame = useRef<HTMLDivElement>(null);
  useFillViewport(frame, '--meet-h');
  const project = useProjectSlug();
  const latest = useQuery({
    ...meetingListQuery({}, undefined, project),
    enabled: meetingKey === undefined,
  });
  // Not the ones that were not imported: there is nothing to read in them.
  const fallback = latest.data?.items.find((m) => m.import.decision !== 'skip')?.key;
  const shown = meetingKey ?? fallback;
  return (
    <div
      ref={frame}
      data-testid="meet-grid"
      className="grid min-h-0 grid-cols-[minmax(0,1fr)] min-[861px]:h-(--meet-h) min-[861px]:grid-cols-[300px_minmax(0,1fr)_240px] min-[1041px]:grid-cols-[340px_minmax(0,1fr)_260px] min-[1241px]:grid-cols-[340px_minmax(0,1fr)_300px]"
    >
      <CallsList selectedKey={shown} search={search} />
      {shown === undefined ? (
        <EmptyDetail loading={latest.isPending} />
      ) : (
        <MeetingPage meetingKey={shown} search={search} />
      )}
    </div>
  );
}

function EmptyDetail({ loading }: { loading: boolean }) {
  return loading ? (
    <div
      role="status"
      aria-label="Loading meeting"
      className="m-7 h-40 animate-pulse rounded-md bg-sunken motion-reduce:animate-none min-[861px]:col-span-2"
    />
  ) : (
    <p className="px-7 py-6 text-md text-fg-3 min-[861px]:col-span-2">
      No recorded meeting yet.
      <ConnectSource />
    </p>
  );
}
