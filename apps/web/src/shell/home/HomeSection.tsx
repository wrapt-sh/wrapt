import { QueryErrorResetBoundary } from '@tanstack/react-query';
import { Component, Suspense, type ErrorInfo, type ReactNode } from 'react';
import { ErrorState, LoadingState } from '@/shell/states/States';

class Boundary extends Component<
  { children: ReactNode; title: string; onReset: () => void },
  { failed: boolean }
> {
  override state = { failed: false };
  static getDerivedStateFromError() {
    return { failed: true };
  }
  override componentDidCatch(error: unknown, info: ErrorInfo): void {
    console.error('A Home section failed to render', error, info.componentStack);
  }
  override render() {
    return this.state.failed ? (
      <ErrorState
        title={this.props.title}
        onRetry={() => {
          this.props.onReset();
          this.setState({ failed: false });
        }}
      />
    ) : (
      this.props.children
    );
  }
}

/**
 * One section of Home (plan E13, SHL-FR-100): it fails alone with its own error state and Retry, and
 * shows a loading state while a lazy part of it loads, so a module's failure never takes Home down.
 */
export function HomeSection({ title, children }: { title: string; children: ReactNode }) {
  return (
    <QueryErrorResetBoundary>
      {({ reset }) => (
        <Boundary title={title} onReset={reset}>
          <Suspense fallback={<LoadingState label="Loading" />}>{children}</Suspense>
        </Boundary>
      )}
    </QueryErrorResetBoundary>
  );
}

/** The quiet pulsing rows of a list that loads. */
export function ListLoading({ label, rows = 3 }: { label: string; rows?: number }) {
  return (
    <div role="status" className="lp-skel">
      <span className="sr-only">{label}</span>
      {Array.from({ length: rows }, (_, n) => (
        <div key={n} aria-hidden="true" className="animate-pulse motion-reduce:animate-none" />
      ))}
    </div>
  );
}
