import type { ToastInput } from '@wrapt/ui';

/**
 * Toasts from code that is not a component (mutation callbacks, the write ledger, boot). `notify`
 * queues; the `ToastBridge` (inside the lazy `Toaster`, see `LazyToaster`) drains the queue into
 * `useToast()`. A toast raised before the bridge mounts waits for it. This file imports no UI
 * runtime, so the entry chunk does not carry the toast code until the first toast.
 */
/** App-only routing metadata; the UI package's ToastInput stays unchanged. */
export type Notification = ToastInput & { key?: string };

const queue: Notification[] = [];
const listeners = new Set<() => void>();
let notified = false;

export function notify(input: Notification): void {
  queue.push(input);
  notified = true;
  for (const listener of [...listeners]) listener();
}

/** Whether `notify` was ever called on this page: the signal to load the toast viewport. */
export function hasNotified(): boolean {
  return notified;
}

/** Removes and returns everything queued so far. */
export function takeNotifications(): Notification[] {
  return queue.splice(0, queue.length);
}

export function subscribeNotifications(listener: () => void): () => void {
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
  };
}
