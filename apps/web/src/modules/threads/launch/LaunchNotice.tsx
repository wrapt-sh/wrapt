import { Icon } from '@wrapt/ui';
import { Info } from 'lucide-react';
import type { ReactNode } from 'react';
import { FailureText } from '../new-thread/FailureLine';
import type { LaunchFailure } from './use-thread-launch';

/** What a launch box says under itself: why a send was refused, and why the thread would wait. */
export function LaunchNotice({
  failure,
  note,
  onOpenInThreads,
}: {
  failure: LaunchFailure | null;
  note: string | null;
  onOpenInThreads: () => void;
}): ReactNode {
  if (!failure && !note) return null;
  return (
    <div className="flex flex-col gap-2">
      {failure ? (
        <p role="alert" className="text-md text-bad-ink">
          {failure.messages.map((message, i) => (
            // The server's messages for different fields may repeat: the index keeps each.
            <span key={i}>
              {i > 0 ? ' ' : null}
              <FailureText text={message} />
            </span>
          ))}
          {failure.openInThreads ? (
            <>
              {' '}
              <button
                type="button"
                className="rounded-sm text-accent-ink underline underline-offset-2"
                onClick={onOpenInThreads}
              >
                Open in Threads
              </button>
            </>
          ) : null}
        </p>
      ) : null}
      {note ? (
        <div
          role="status"
          className="flex items-start gap-1.75 rounded-lg bg-sunken px-2.5 py-1.75 text-[12.5px] leading-[1.45] text-fg-2"
        >
          <Icon icon={Info} size={13} className="mt-0.5 flex-none" />
          <span>{note}</span>
        </div>
      ) : null}
    </div>
  );
}
