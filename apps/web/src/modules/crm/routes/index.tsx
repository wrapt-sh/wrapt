import { createFileRoute } from '@tanstack/react-router';
import { Board } from '../components/Board';
import { CrmLayout } from '../components/CrmLayout';
import { crmSearchSchema } from '../search-params';

export const Route = createFileRoute('/crm/')({
  validateSearch: crmSearchSchema,
  component: PipelineRoute,
});

/** `/crm`: the Pipeline tab. */
function PipelineRoute() {
  const search = Route.useSearch();
  return (
    <CrmLayout search={search}>
      <Board search={search} />
    </CrmLayout>
  );
}
