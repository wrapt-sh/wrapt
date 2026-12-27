import { createFileRoute } from '@tanstack/react-router';
import { AbDetail } from '../components/AbDetail';
import { AbLayout } from '../components/AbLayout';
import { abSearchSchema } from '../search-params';

export const Route = createFileRoute('/ab/$ref')({
  validateSearch: abSearchSchema,
  staticData: { title: 'A/B tests', icon: 'ab' },
  component: AbRefRoute,
});

/** The split around one test: the list and, in the pane, the test (mockup `vExperiments`). */
function AbRefRoute() {
  const { ref } = Route.useParams();
  const search = Route.useSearch();
  return (
    <AbLayout currentKey={ref} search={search}>
      <AbDetail refKey={ref} />
    </AbLayout>
  );
}
