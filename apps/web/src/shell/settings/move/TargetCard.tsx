import { Button, Pill } from '@wrapt/ui';
import { WriteGate } from '@/shell/states/WriteGate';
import type { MoveAttempt } from './api';
import { Fine, Panel } from './ui';

type Target = NonNullable<MoveAttempt['target']>;

/** The connected server (mockup `mvTarget`): its address, the two versions, and Release. */
export function TargetCard({
  target,
  busy,
  onRelease,
}: {
  target: Target;
  busy: boolean;
  onRelease: () => void;
}) {
  return (
    <Panel>
      <div className="flex flex-wrap items-center gap-3">
        <div className="flex min-w-0 flex-1 flex-col gap-0.5">
          <span className="text-md font-medium [overflow-wrap:anywhere]">{target.origin}</span>
          <Fine>
            Wrapt {target.release} on the server · {target.source_release} here
          </Fine>
        </div>
        <Pill variant="run">Ready to receive</Pill>
        <WriteGate>
          {(disabled) => (
            <Button variant="ghost" size="sm" disabled={disabled || busy} onClick={onRelease}>
              Release this server
            </Button>
          )}
        </WriteGate>
      </div>
    </Panel>
  );
}
