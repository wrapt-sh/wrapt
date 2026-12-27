import { createFileRoute } from '@tanstack/react-router';
import { LibraryScreen } from '../components/LibraryScreen';
import { NotesLayout } from '../components/NotesLayout';
import { librarySearchSchema } from '../library-model';

export const Route = createFileRoute('/notes/library')({
  validateSearch: librarySearchSchema,
  component: LibraryRoute,
});

/** `/notes/library`, and `?tab=recents` or `?tab=private`. */
function LibraryRoute() {
  const { tab = 'teamspaces' } = Route.useSearch();
  return (
    <NotesLayout>
      <LibraryScreen tab={tab} />
    </NotesLayout>
  );
}
