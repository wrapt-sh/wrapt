import { createFileRoute } from '@tanstack/react-router';
import { CompanyPage } from '../components/CompanyPage';
import { detailSearchSchema } from '../search-params';

export const Route = createFileRoute('/crm/companies/$key')({
  validateSearch: detailSearchSchema,
  component: CompanyRoute,
});

/** `/crm/companies/C-n`: the company page. */
function CompanyRoute() {
  const { key } = Route.useParams();
  return <CompanyPage refId={key} />;
}
