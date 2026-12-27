import { createFileRoute } from '@tanstack/react-router';
import { RevenueScreen } from '../components/RevenueScreen';
import { revenueSearchSchema } from '../search-params';

export const Route = createFileRoute('/revenue/')({
  validateSearch: revenueSearchSchema,
  staticData: { title: 'Revenue', icon: 'revenue' },
  component: RevenueRoute,
});

/** `/revenue`: the tabs of the Revenue page, `?tab=` and `?source=` in the URL. */
function RevenueRoute() {
  return <RevenueScreen search={Route.useSearch()} />;
}
