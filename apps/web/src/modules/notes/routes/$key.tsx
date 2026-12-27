import { createFileRoute } from '@tanstack/react-router';
import { NoteScreen } from '../components/NoteScreen';
import { NotesLayout } from '../components/NotesLayout';
import { dialogSearchSchema, RouteDialogs } from '../components/RouteDialogs';

export const Route = createFileRoute('/notes/$key')({
  // `peek` and the other shell keys are the root route's; the dialog params are the page's own.
  validateSearch: dialogSearchSchema,
  component: NoteRoute,
});

function NoteRoute() {
  const { key } = Route.useParams();
  const search = Route.useSearch();
  return (
    <NotesLayout currentKey={key}>
      <NoteScreen noteKey={key} />
      <RouteDialogs search={search} pageKey={key} />
    </NotesLayout>
  );
}
