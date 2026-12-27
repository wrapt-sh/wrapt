import { Component, type ErrorInfo, type ReactNode } from 'react';
import { RootError } from './RootError';

interface State {
  error: unknown;
  failed: boolean;
}

/** Catches errors outside the router (providers, boot) and renders RootError. */
export class AppErrorBoundary extends Component<{ children: ReactNode }, State> {
  override state: State = { error: undefined, failed: false };

  static getDerivedStateFromError(error: unknown): State {
    return { error, failed: true };
  }

  override componentDidCatch(error: unknown, info: ErrorInfo): void {
    console.error('Unhandled application error', error, info.componentStack);
  }

  override render(): ReactNode {
    if (this.state.failed) return <RootError />;
    return this.props.children;
  }
}
