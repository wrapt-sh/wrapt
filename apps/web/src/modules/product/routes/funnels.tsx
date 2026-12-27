import { createFileRoute } from '@tanstack/react-router';
import { FunnelsTab } from '../components/FunnelsTab';
import { productSearchSchema } from '../search-params';
import { PRODUCT_VIEW } from '../tabs';

export const Route = createFileRoute('/product/funnels')({
  validateSearch: productSearchSchema,
  staticData: PRODUCT_VIEW,
  component: FunnelsTabRoute,
});

/** `/product/funnels`: the funnels tab. */
function FunnelsTabRoute() {
  return <FunnelsTab search={Route.useSearch()} />;
}
