import { Button } from '@wrapt/ui';
import {
  Component,
  lazy,
  type ComponentType,
  type ErrorInfo,
  type LazyExoticComponent,
  type ReactNode,
} from 'react';
import { isChunkLoadError, versionStore, type VersionStore } from '@/shell/system/version-store';

type Loader<P> = () => Promise<{ default: ComponentType<P> }>;

export interface RetryableLazy<P> {
  (props: P): ReactNode;
  /** Forgets a failed import: the next render asks the loader again. */
  reset: () => void;
}

/**
 * `React.lazy` that can try again. `lazy` caches a rejected import for good, so a boundary that
 * only re-renders would show the same failure. `reset()` swaps in a fresh lazy component.
 */
export function createRetryableLazy<P extends object>(loader: Loader<P>): RetryableLazy<P> {
  // Each `lazy` gets its own promise: React 19 loops forever on a `lazy` whose promise it has
  // already settled for another component, which is what a cached loader (the palette's) returns.
  const fresh = () => lazy(() => loader().then((module) => module));
  let Current: LazyExoticComponent<ComponentType<P>> = fresh();
  const Retryable = ((props: P) => <Current {...props} />) as RetryableLazy<P>;
  Retryable.reset = () => {
    Current = fresh();
  };
  return Retryable;
}

interface Props {
  children: ReactNode;
  /** Called by Reload, before the children render again: reset the lazy components here. */
  onReload?: () => void;
  /** Called when the boundary catches a failure (a chunk that did not load, a render error). */
  onError?: () => void;
  /** Overlays (palette, peek, help) show the notice pinned to a corner; the menu shows it inline. */
  floating?: boolean;
  /** Where a chunk-load failure is reported; the app's version store by default. */
  versionStore?: VersionStore;
}

interface State {
  failed: boolean;
}

/**
 * Catches a failed chunk load of a lazy part of the frame (palette, peek, help sheet, account
 * menu) and shows a compact notice with Reload, so the rest of the frame keeps working instead
 * of the whole app falling to the root error view.
 */
export class LazyBoundary extends Component<Props, State> {
  override state: State = { failed: false };

  static getDerivedStateFromError(): State {
    return { failed: true };
  }

  override componentDidCatch(error: unknown, info: ErrorInfo): void {
    console.error('Could not load a part of the page', error, info.componentStack);
    // A chunk that does not load means the deployed build moved on: offer the new version (plan D8).
    if (isChunkLoadError(error)) (this.props.versionStore ?? versionStore).getState().chunkFailed();
    this.props.onError?.();
  }

  override componentWillUnmount(): void {
    // Closed while failed (an overlay closed with its shortcut): the next mount must ask again,
    // not meet the cached rejection.
    if (this.state.failed) this.props.onReload?.();
  }

  private readonly reload = () => {
    this.props.onReload?.();
    this.setState({ failed: false });
  };

  override render(): ReactNode {
    if (!this.state.failed) return this.props.children;
    return (
      <div
        role="alert"
        className={
          'flex items-center gap-2 rounded-md border border-line bg-surface px-3 py-2 text-sm' +
          (this.props.floating ? ' fixed right-4 bottom-4 z-(--z-popover) shadow-md' : '')
        }
      >
        <span>Could not load this part.</span>
        <Button size="sm" onClick={this.reload}>
          Reload
        </Button>
      </div>
    );
  }
}
