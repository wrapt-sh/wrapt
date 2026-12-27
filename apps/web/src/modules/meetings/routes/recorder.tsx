import { createFileRoute } from '@tanstack/react-router';
import { usePhoneLayout } from '@/shell/sdk';
import { MeetingsFrame } from '../components/MeetingsFrame';
import { RecorderPanels } from '../components/RecorderPanels';
import { emptySearchSchema } from '../search-params';

export const Route = createFileRoute('/meetings/recorder')({
  validateSearch: emptySearchSchema,
  component: RecorderRoute,
});

/** `/meetings/recorder`: connections, next meetings, rules and imports. (G10.2). */
function RecorderRoute() {
  // Phone (OS3e): the recorder is set up on desktop; the calls list and recordings stay.
  const phone = usePhoneLayout();
  return (
    <MeetingsFrame tab="recorder">
      {phone ? (
        <p data-slot="recorder-note" className="px-4 py-6 text-md text-fg-2">
          The recorder is on desktop. Open Calls to read and play your meetings.
        </p>
      ) : (
        <RecorderPanels />
      )}
    </MeetingsFrame>
  );
}
