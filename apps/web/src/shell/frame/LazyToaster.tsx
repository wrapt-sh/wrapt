import { Suspense, useSyncExternalStore } from 'react';
import { hasNotified, subscribeNotifications } from '@/data/notify';
import { createRetryableLazy, LazyBoundary } from './LazyBoundary';

// The toast code (Base UI toast and its shared parts) is ~17 KB gzip: it loads with the first
// `notify`, not with the entry chunk.
const BridgedToaster = createRetryableLazy(() => import('@/data/ToastBridge'));

/** Mounts the toast viewport once a toast has been raised (it drains the queue when it mounts). */
export function LazyToaster() {
  const requested = useSyncExternalStore(subscribeNotifications, hasNotified, () => false);
  if (!requested) return null;
  return (
    <LazyBoundary onReload={BridgedToaster.reset} floating>
      <Suspense fallback={null}>
        <BridgedToaster />
      </Suspense>
    </LazyBoundary>
  );
}
