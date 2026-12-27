import { createFileRoute } from '@tanstack/react-router';
import { CrmLayout } from '../components/CrmLayout';
import { SignalsList } from '../components/SignalsList';
import { crmSearchSchema } from '../search-params';

export const Route = createFileRoute('/crm/signals')({
  validateSearch: crmSearchSchema,
  component: SignalsRoute,
});

/** `/crm/signals`: the Signals tab (CRM-FR-30). */
function SignalsRoute() {
  const search = Route.useSearch();
  return (
    <CrmLayout search={search}>
      <SignalsList owner={search.owner} />
    </CrmLayout>
  );
}
