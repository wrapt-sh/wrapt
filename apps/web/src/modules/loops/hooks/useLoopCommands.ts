import { useCommand } from '@/shell/sdk';
import type { Action, LoopActions } from '../permissions';

export interface LoopCommandHandlers {
  runNow: () => void;
  test: () => void;
  pause: () => void;
  resume: () => void;
  publish: () => void;
}

const available = (action: Action): boolean => action.visible && !action.disabled;

/**
 * The palette commands of the open loop (D13): *Run now*, *Test*, *Pause*, *Resume* and *Publish*.
 * They follow the same permission table as the header buttons, so a command is offered exactly
 * when its button is shown and enabled, and they leave the palette with the loop.
 */
export function useLoopCommands(
  loopKey: string,
  actions: LoopActions,
  handlers: LoopCommandHandlers,
): void {
  const keywords = [loopKey, 'loop'];
  useCommand({
    id: 'loops.run-now',
    title: 'Run now',
    keywords,
    when: () => available(actions.runNow),
    run: handlers.runNow,
  });
  useCommand({
    id: 'loops.test',
    title: 'Test',
    keywords: [...keywords, 'dry run'],
    when: () => available(actions.test),
    run: handlers.test,
  });
  useCommand({
    id: 'loops.pause',
    title: 'Pause',
    keywords,
    when: () => available(actions.pause),
    run: handlers.pause,
  });
  useCommand({
    id: 'loops.resume',
    title: 'Resume',
    keywords,
    when: () => available(actions.resume),
    run: handlers.resume,
  });
  useCommand({
    id: 'loops.publish',
    title: 'Publish',
    keywords: [...keywords, 'review access'],
    when: () => available(actions.publish),
    run: handlers.publish,
  });
}
