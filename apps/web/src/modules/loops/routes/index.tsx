import { createFileRoute } from '@tanstack/react-router';
import { LoopsHome } from '../components/LoopsHome';
import { LoopsLayout } from '../components/LoopsLayout';
import { loopSearchSchema } from '../search-params';

export const Route = createFileRoute('/loops/')({
  validateSearch: loopSearchSchema,
  component: LoopsRoute,
});

/** `/loops` hands over to the first loop (keeping the dialog params); with none it shows the empty state. */
function LoopsRoute() {
  const search = Route.useSearch();
  return (
    <LoopsLayout search={search}>
      <LoopsHome search={search} />
    </LoopsLayout>
  );
}
