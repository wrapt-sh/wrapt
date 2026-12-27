import { lazy, Suspense } from 'react';
import { usePresence } from '../chat/use-presence';
import type { Thread } from '../types';

/* The browser console is its own chunk: AG4's <Console> loads xterm only after it mounts. */
const ConsoleTerminal = lazy(() => import('./ConsoleTerminal'));

/**
 * The Console view (mockup `.th-console`; AG6b D8). The terminal's tab bar is the whole chrome:
 * the header's Chat | Console switch moves the agent, so there is no "Console has the agent" row
 * (OS5c-3 D1).
 */
export function ConsoleView({ thread }: { thread: Thread }) {
  const ping = usePresence(thread.key);
  return (
    <div className="flex min-h-0 flex-1 flex-col overflow-hidden">
      <Suspense
        fallback={
          <div role="status" className="flex-1 bg-term-bg px-5.5 py-4 text-xs text-term-fg">
            Loading the terminal…
          </div>
        }
      >
        <ConsoleTerminal threadKey={thread.key} agent={thread.agent} onActivity={ping} />
      </Suspense>
    </div>
  );
}

export default ConsoleView;
