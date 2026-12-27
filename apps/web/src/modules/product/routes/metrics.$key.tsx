import { createFileRoute } from '@tanstack/react-router';
import { MetricPage } from '../components/MetricPage';
import { productSearchSchema } from '../search-params';
import { PRODUCT_VIEW } from '../tabs';

export const Route = createFileRoute('/product/metrics/$key')({
  validateSearch: productSearchSchema,
  staticData: PRODUCT_VIEW,
  component: MetricRoute,
});

/** `/product/metrics/MET-n`: the metric page. */
function MetricRoute() {
  const { key } = Route.useParams();
  return <MetricPage metricKey={key} />;
}
