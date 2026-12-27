import { createFileRoute } from '@tanstack/react-router';
import { lazy, Suspense } from 'react';
import { campaignsSearchSchema } from '../search-params';

const CampaignList = lazy(() =>
  import('../components/CampaignList').then((m) => ({ default: m.CampaignList })),
);

export const Route = createFileRoute('/campaigns/')({
  // `peek` and the other shell keys are the root route's; the filters, `view` and `new` are the
  // list's own.
  validateSearch: campaignsSearchSchema,
  component: CampaignsRoute,
});

/** `/campaigns`: the list, with `?view=board|calendar|portfolio` for the other views. */
function CampaignsRoute() {
  const search = Route.useSearch();
  return (
    <Suspense
      fallback={
        <p role="status" className="px-5 pt-4 text-md text-fg-2">
          Loading…
        </p>
      }
    >
      <CampaignList search={search} />
    </Suspense>
  );
}
