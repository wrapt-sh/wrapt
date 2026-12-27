import { Button } from '@wrapt/ui';
import { useQuery } from '@tanstack/react-query';
import { useProjectSlug } from '@/shell/sdk';
import { recorderQuery } from '../requests';
import { ConnectedPanel } from './ConnectedPanel';
import { ImportsPanel } from './ImportsPanel';
import { NextMeetingsPanel } from './NextMeetingsPanel';
import { RulesPanel } from './RulesPanel';

/**
 * The Recorder sub-tab (mockup `recorderBody`): the left column holds Connected, Next meetings and
 * Imports (in place of Storage), the right one the Rules. Two columns down to the mockup's 860 px.
 */
export function RecorderPanels() {
  const project = useProjectSlug();
  const status = useQuery(recorderQuery(project));
  if (status.isError)
    return (
      <div className="px-6 pt-5 pb-8">
        <div role="alert" className="flex flex-col items-start gap-2 text-sm text-fg-2">
          <span>Could not load the recorder.</span>
          <Button
            size="sm"
            onClick={() => {
              void status.refetch();
            }}
          >
            Try again
          </Button>
        </div>
      </div>
    );
  if (status.data === undefined)
    return (
      <div className="px-6 pt-5 pb-8">
        <div
          role="status"
          aria-label="Loading the recorder"
          className="h-40 animate-pulse rounded-md bg-sunken motion-reduce:animate-none"
        />
      </div>
    );
  return (
    <div className="px-6 pt-5 pb-8">
      <div className="grid grid-cols-2 items-start gap-4 max-[860px]:grid-cols-[minmax(0,1fr)]">
        <div className="grid min-w-0 gap-4">
          <ConnectedPanel connections={status.data.connections} />
          <NextMeetingsPanel />
          <ImportsPanel status={status.data} />
        </div>
        <RulesPanel rules={status.data.rules} />
      </div>
    </div>
  );
}
