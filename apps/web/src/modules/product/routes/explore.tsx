import { createFileRoute } from '@tanstack/react-router';
import { ExploreTab } from '../components/ExploreTab';
import { productSearchSchema } from '../search-params';
import { PRODUCT_VIEW } from '../tabs';

export const Route = createFileRoute('/product/explore')({
  validateSearch: productSearchSchema,
  staticData: PRODUCT_VIEW,
  component: ExploreRoute,
});

/** `/product/explore`: the event explorer. */
function ExploreRoute() {
  return <ExploreTab search={Route.useSearch()} />;
}
