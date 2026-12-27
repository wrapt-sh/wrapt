import { usePluginEnabled } from '@/shell/sdk';
import { Dsec } from './Dsec';

/**
 * The Meetings section. Meetings (CC2) is not built yet, so this shows the mockup's empty state;
 * `company` is the key the recorder will link calls to.
 */
export function CompanyMeetings({ company }: { company: string }) {
  // The section links to Meetings; without the plugin there is nothing to show (PL5).
  if (!usePluginEnabled('meetings')) return null;
  return (
    <Dsec title="Meetings">
      <span className="text-md text-fg-3" data-company={company}>
        No calls yet. The recorder links calls here when an attendee’s email matches.
      </span>
    </Dsec>
  );
}
