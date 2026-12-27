import { createFileRoute } from '@tanstack/react-router';
import { AbHome } from '../components/AbHome';
import { AbLayout } from '../components/AbLayout';
import { abSearchSchema } from '../search-params';

export const Route = createFileRoute('/ab/')({
  validateSearch: abSearchSchema,
  staticData: { title: 'A/B tests', icon: 'ab' },
  component: AbRoute,
});

/** `/ab` hands over to the first test of the tab (keeping the modal's params). */
function AbRoute() {
  const search = Route.useSearch();
  return (
    <AbLayout search={search}>
      <AbHome search={search} />
    </AbLayout>
  );
}
