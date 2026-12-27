import { Component, Suspense, type ReactNode } from 'react';
import { useTaskExtras, type TaskExtraProps } from '@/shell/sdk';
import { TaskLoading } from './TaskLoading';

/** A module's slot that fails renders nothing: one module must not break the task. */
class Quiet extends Component<{ children: ReactNode }, { failed: boolean }> {
  override state = { failed: false };
  static getDerivedStateFromError() {
    return { failed: true };
  }
  override componentDidCatch(error: unknown) {
    console.error('A task extra failed to render', error);
  }
  override render() {
    return this.state.failed ? null : this.props.children;
  }
}

/**
 * What other modules add to a task (`ModuleManifest.taskExtras`): their sections in the drawer
 * and page. Tasks never imports the contributing module.
 */
export function TaskExtraSections(props: TaskExtraProps) {
  const extras = useTaskExtras();
  return (
    <>
      {extras.map(({ module, Section }) =>
        Section ? (
          <Quiet key={module}>
            <Suspense fallback={null}>
              <Section {...props} />
            </Suspense>
          </Quiet>
        ) : null,
      )}
    </>
  );
}

/** The agent threads of the task and the field that starts one, contributed by Threads. */
export function TaskExtraAgents(props: TaskExtraProps) {
  const extras = useTaskExtras();
  return (
    <>
      {extras.map(({ module, Agents }) =>
        Agents ? (
          <Quiet key={module}>
            <Suspense fallback={<TaskLoading label="Loading agents" className="h-30" />}>
              <Agents {...props} />
            </Suspense>
          </Quiet>
        ) : null,
      )}
    </>
  );
}

/** The small properties other modules add to a task card or row. */
export function TaskExtraChips(props: TaskExtraProps) {
  const extras = useTaskExtras();
  return (
    <>
      {extras.map(({ module, Chip }) =>
        Chip ? (
          <Quiet key={module}>
            <Suspense fallback={null}>
              <Chip {...props} />
            </Suspense>
          </Quiet>
        ) : null,
      )}
    </>
  );
}
