import { NewThreadPane } from '../new-thread/NewThreadPane';
import { ThreadsFrame } from './ThreadsFrame';

/**
 * `/threads` (threads-composer TC3): the new-thread composer, docked at the bottom of an empty
 * conversation column. It no longer hands over to the latest open thread. On a phone `/threads` is
 * the list step (the frame shows the list and leaves this out); `?new=1` is the composer step.
 */
export function SessionsScreen() {
  return (
    <ThreadsFrame aside={false}>
      <NewThreadPane />
    </ThreadsFrame>
  );
}
