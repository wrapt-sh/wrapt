import { createFileRoute } from '@tanstack/react-router';
import { CompanyPage } from '../components/CompanyPage';
import { detailSearchSchema } from '../search-params';

export const Route = createFileRoute('/crm/deals/$key')({
  validateSearch: detailSearchSchema,
  component: DealRoute,
});

/** `/crm/deals/D-n`: the deal's company page with that deal selected (no redirect that drops it, S4). */
function DealRoute() {
  const { key } = Route.useParams();
  return <CompanyPage refId={key} />;
}
