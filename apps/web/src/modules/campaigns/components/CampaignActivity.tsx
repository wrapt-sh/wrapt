import { Suspense } from 'react';
import { ActivityStream } from '@/shell/sdk';
import type { Campaign } from '../types';

/**
 * The Activity tab (mockup `cpPage` activity): the shell's activity and comment stream of the
 * campaign. The Campaigns API has no per-campaign history read yet (the backend writes activity
 * entries but nothing serves them per entity), so the tab shows the stream and nothing guessed.
 */
export function CampaignActivity({ campaign }: { campaign: Campaign }) {
  return (
    <div className="flex flex-col gap-4">
      <Suspense
        fallback={
          <p role="status" className="text-sm text-fg-3">
            Loading comments…
          </p>
        }
      >
        <ActivityStream subject={campaign.key} />
      </Suspense>
    </div>
  );
}
