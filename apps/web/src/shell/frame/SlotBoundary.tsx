import { Component, Suspense, type ErrorInfo, type ReactNode } from 'react';

interface State {
  failed: boolean;
}

class Quiet extends Component<{ children: ReactNode }, State> {
  override state: State = { failed: false };

  static getDerivedStateFromError(): State {
    return { failed: true };
  }

  override componentDidCatch(error: unknown, info: ErrorInfo): void {
    console.error('A module slot failed to render', error, info.componentStack);
  }

  override render(): ReactNode {
    return this.state.failed ? null : this.props.children;
  }
}

/**
 * Wraps one module-supplied slot of the frame (a status item, a tab count, a nav indicator): it
 * renders nothing while a lazy chunk loads and nothing if the slot fails, so one module can never
 * break the bar it contributes to.
 */
export function SlotBoundary({ children }: { children: ReactNode }) {
  return (
    <Quiet>
      <Suspense fallback={null}>{children}</Suspense>
    </Quiet>
  );
}
