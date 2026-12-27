import { createFileRoute } from '@tanstack/react-router';
import { CallsScreen } from '../components/CallsScreen';
import { MeetingsFrame } from '../components/MeetingsFrame';
import { callsSearchSchema } from '../search-params';

export const Route = createFileRoute('/meetings/')({
  validateSearch: callsSearchSchema,
  component: CallsRoute,
});

/** `/meetings`: Calls, with the most recent recorded meeting open (mockup `vMeetings`). */
function CallsRoute() {
  const search = Route.useSearch();
  return (
    <MeetingsFrame tab="calls">
      <CallsScreen search={search} />
    </MeetingsFrame>
  );
}
