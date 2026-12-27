import { toApiError } from '@wrapt/api-client/query';
import { Button } from '@wrapt/ui';
import { useQuery } from '@tanstack/react-query';
import { meetingQuery } from '../requests';
import type { ListKeep, MeetingSearch } from '../search-params';
import { DetailsRail } from './DetailsRail';
import { MeetingDetail } from './MeetingDetail';

/**
 * One meeting in the Calls grid: the detail (header, tabs, body) and the details rail. It loads the
 * meeting and shows the loading, missing and error states in the two columns the meeting takes.
 */
export function MeetingPage({
  meetingKey,
  search,
}: {
  meetingKey: string;
  search: ListKeep & Pick<MeetingSearch, 'tab' | 't' | 'capture'>;
}) {
  const query = useQuery(meetingQuery(meetingKey));
  // A row of the cached list stands in while the meeting loads: it has no summary or items yet.
  const meeting = query.isPlaceholderData ? undefined : query.data;
  if (meeting) {
    return (
      <>
        <div data-page-scroll className="min-h-0 min-w-0 overflow-y-auto">
          <MeetingDetail key={meeting.key} meeting={meeting} search={search} />
        </div>
        <DetailsRail key={meeting.key} meeting={meeting} />
      </>
    );
  }
  if (query.isError) {
    const kind = toApiError(query.error).kind;
    const gone = kind === 'not_found' || kind === 'forbidden';
    return (
      <div
        role="alert"
        className="flex flex-col items-start gap-2 px-7 py-6 text-md text-fg-2 min-[861px]:col-span-2"
      >
        <b className="font-medium text-fg">
          {gone
            ? 'This meeting does not exist, or you cannot see it.'
            : 'Could not load this meeting.'}
        </b>
        {!gone && (
          <Button
            size="sm"
            onClick={() => {
              void query.refetch();
            }}
          >
            Try again
          </Button>
        )}
      </div>
    );
  }
  return (
    <div
      role="status"
      aria-label="Loading meeting"
      className="m-7 h-40 animate-pulse rounded-md bg-sunken motion-reduce:animate-none min-[861px]:col-span-2"
    />
  );
}
