import { createFileRoute } from '@tanstack/react-router';
import { CompaniesList } from '../components/CompaniesList';
import { CrmLayout } from '../components/CrmLayout';
import { crmSearchSchema } from '../search-params';

export const Route = createFileRoute('/crm/companies/')({
  validateSearch: crmSearchSchema,
  component: CompaniesRoute,
});

/** `/crm/companies`: the Companies tab. */
function CompaniesRoute() {
  const search = Route.useSearch();
  return (
    <CrmLayout search={search}>
      <CompaniesList search={search} />
    </CrmLayout>
  );
}
