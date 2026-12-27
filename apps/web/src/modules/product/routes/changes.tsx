import { createFileRoute } from '@tanstack/react-router';
import { ChangesTab } from '../components/ChangesTab';
import { productSearchSchema } from '../search-params';
import { PRODUCT_VIEW } from '../tabs';

export const Route = createFileRoute('/product/changes')({
  validateSearch: productSearchSchema,
  staticData: PRODUCT_VIEW,
  component: ChangesTabRoute,
});

/** `/product/changes`: the changes tab. */
function ChangesTabRoute() {
  return <ChangesTab search={Route.useSearch()} />;
}
