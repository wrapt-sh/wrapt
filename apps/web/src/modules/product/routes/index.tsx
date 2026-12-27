import { createFileRoute } from '@tanstack/react-router';
import { MetricsTab } from '../components/MetricsTab';
import { productSearchSchema } from '../search-params';
import { PRODUCT_VIEW } from '../tabs';

export const Route = createFileRoute('/product/')({
  validateSearch: productSearchSchema,
  staticData: PRODUCT_VIEW,
  component: MetricsTabRoute,
});

/** `/product`: the index tab. */
function MetricsTabRoute() {
  return <MetricsTab search={Route.useSearch()} />;
}
