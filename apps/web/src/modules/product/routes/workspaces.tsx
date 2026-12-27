import { createFileRoute } from '@tanstack/react-router';
import { WorkspacesTab } from '../components/WorkspacesTab';
import { productSearchSchema } from '../search-params';
import { PRODUCT_VIEW } from '../tabs';

export const Route = createFileRoute('/product/workspaces')({
  validateSearch: productSearchSchema,
  staticData: PRODUCT_VIEW,
  component: WorkspacesRoute,
});

/** `/product/workspaces`: accounts, the account drawer and the live stream. */
function WorkspacesRoute() {
  return <WorkspacesTab search={Route.useSearch()} />;
}
