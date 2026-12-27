import { createFileRoute } from '@tanstack/react-router';
import { MeetingsFrame } from '../components/MeetingsFrame';
import { ActionItemsTable } from '../components/ActionItemsTable';
import { actionsSearchSchema } from '../search-params';

export const Route = createFileRoute('/meetings/actions')({
  validateSearch: actionsSearchSchema,
  component: ActionsRoute,
});

/** `/meetings/actions`: every action item from every recorded call (G10.1). */
function ActionsRoute() {
  const search = Route.useSearch();
  return (
    <MeetingsFrame tab="actions">
      <ActionItemsTable search={search} />
    </MeetingsFrame>
  );
}
