import { createFileRoute } from '@tanstack/react-router';
import { CatalogTab } from '../components/CatalogTab';
import { productSearchSchema } from '../search-params';
import { PRODUCT_VIEW } from '../tabs';

export const Route = createFileRoute('/product/catalog')({
  validateSearch: productSearchSchema,
  staticData: PRODUCT_VIEW,
  component: CatalogRoute,
});

/** `/product/catalog`: the metric catalog. */
function CatalogRoute() {
  return <CatalogTab search={Route.useSearch()} />;
}
