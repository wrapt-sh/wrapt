import { createFileRoute } from '@tanstack/react-router';
import { RetentionTab } from '../components/RetentionTab';
import { productSearchSchema } from '../search-params';
import { PRODUCT_VIEW } from '../tabs';

export const Route = createFileRoute('/product/retention')({
  validateSearch: productSearchSchema,
  staticData: PRODUCT_VIEW,
  component: RetentionTabRoute,
});

/** `/product/retention`: the retention tab. */
function RetentionTabRoute() {
  return <RetentionTab search={Route.useSearch()} />;
}
