import { createFileRoute } from '@tanstack/react-router';
import { CallsScreen } from '../components/CallsScreen';
import { MeetingsFrame } from '../components/MeetingsFrame';
import { meetingSearchSchema } from '../search-params';

export const Route = createFileRoute('/meetings/$key')({
  validateSearch: meetingSearchSchema,
  component: MeetingRoute,
});

/** `/meetings/$key?tab=&t=&capture=&q=&filter=`: one meeting, in the Calls tab (D22). */
function MeetingRoute() {
  const { key } = Route.useParams();
  const search = Route.useSearch();
  return (
    <MeetingsFrame tab="calls">
      <CallsScreen meetingKey={key} search={search} />
    </MeetingsFrame>
  );
}
