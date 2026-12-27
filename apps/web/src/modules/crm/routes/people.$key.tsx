import { createFileRoute } from '@tanstack/react-router';
import { PersonPage } from '../components/PersonPage';
import { detailSearchSchema } from '../search-params';

export const Route = createFileRoute('/crm/people/$key')({
  validateSearch: detailSearchSchema,
  component: PersonRoute,
});

/** `/crm/people/P-n`: the person page. */
function PersonRoute() {
  const { key } = Route.useParams();
  return <PersonPage refId={key} />;
}
