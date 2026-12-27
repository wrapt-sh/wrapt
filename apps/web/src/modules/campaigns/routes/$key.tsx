import { createFileRoute } from '@tanstack/react-router';
import { lazy, Suspense } from 'react';
import { campaignSearchSchema } from '../search-params';

const CampaignPage = lazy(() =>
  import('../components/CampaignPage').then((m) => ({ default: m.CampaignPage })),
);

export const Route = createFileRoute('/campaigns/$key')({
  validateSearch: campaignSearchSchema,
  component: CampaignRoute,
});

/** `/campaigns/MC-n`: the campaign page. */
function CampaignRoute() {
  const { key } = Route.useParams();
  const search = Route.useSearch();
  return (
    <Suspense
      fallback={
        <p role="status" className="px-5 pt-4 text-md text-fg-2">
          Loading…
        </p>
      }
    >
      <CampaignPage campaignKey={key} search={search} />
    </Suspense>
  );
}
