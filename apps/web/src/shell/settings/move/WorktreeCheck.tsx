import { SegmentedControl } from '@wrapt/ui';
import { WriteGate } from '@/shell/states/WriteGate';
import type { MoveChecks, MoveDecision, MoveHostThread } from './api';
import { Fine, Panel, Row } from './ui';

type Choice = MoveDecision | 'undecided';

function DecisionControl({
  thread,
  busy,
  onDecide,
}: {
  thread: MoveHostThread;
  busy: boolean;
  onDecide: (key: string, decision: MoveDecision) => void;
}) {
  return (
    <WriteGate>
      {(disabled) => (
        <SegmentedControl<Choice>
          label={`What happens to ${thread.title}`}
          value={(thread.decision as MoveDecision | null | undefined) ?? 'undecided'}
          options={[
            { value: 'end', label: 'End', disabled: disabled || busy },
            { value: 'leave_suspended', label: 'Leave suspended here', disabled: disabled || busy },
          ]}
          onValueChange={(value) => {
            if (value !== 'undecided') onDecide(thread.key, value);
          }}
        />
      )}
    </WriteGate>
  );
}

/** "Threads on this computer's worktree runner" (mockup `mvThreads`): End or Leave suspended each. */
export function WorktreeCheck({
  worktree,
  busy,
  onDecide,
}: {
  worktree: MoveChecks['worktree'];
  busy: boolean;
  onDecide: (key: string, decision: MoveDecision) => void;
}) {
  if (worktree.threads.length === 0) return null;
  const n = worktree.threads.length;
  return (
    <Panel
      title="Threads on this computer's worktree runner"
      hint={`${String(n)} ${n === 1 ? 'thread' : 'threads'}`}
    >
      <div>
        {worktree.threads.map((thread) => (
          <Row
            key={thread.key}
            actions={
              <>
                <DecisionControl thread={thread} busy={busy} onDecide={onDecide} />
                <a
                  href={`/threads/${thread.key}`}
                  target="_blank"
                  rel="noreferrer"
                  className="text-sm text-accent-ink underline-offset-2 hover:underline"
                >
                  Open thread
                </a>
              </>
            }
          >
            <b className="font-medium">{thread.title}</b>
            <span className="text-fg-2">{thread.owner_name}</span>
          </Row>
        ))}
      </div>
      <Fine>
        Threads left here can resume only if Wrapt moves back to this computer. Push their branches
        from the thread first if you need the work elsewhere.
      </Fine>
    </Panel>
  );
}
