import { useQuery } from '@tanstack/react-query';
import { createFileRoute } from '@tanstack/react-router';
import { NotesHome } from '../components/NotesHome';
import { NotesLayout } from '../components/NotesLayout';
import { dialogSearchSchema, RouteDialogs } from '../components/RouteDialogs';
import { recentQuery } from '../requests';

export const Route = createFileRoute('/notes/')({
  validateSearch: dialogSearchSchema,
  component: NotesRoute,
});

/** `/notes` hands over to a page (keeping the dialog params); with no page it shows the empty state. */
function NotesRoute() {
  const search = Route.useSearch();
  const recent = useQuery(recentQuery());
  return (
    <NotesLayout>
      <NotesHome recent={recent} />
      {/* A page opens the dialogs itself; here only the empty state needs them. */}
      {recent.data?.items.length === 0 && <RouteDialogs search={search} />}
    </NotesLayout>
  );
}
