/**
 * React bindings of the realtime client: the one React-dependent subpath of this package
 * (`@wrapt/api-client/realtime/react`).
 */
import {
  createContext,
  createElement,
  useContext,
  useEffect,
  useMemo,
  useSyncExternalStore,
  type ReactNode,
} from 'react';
import type { ConnectionState, RealtimeClient } from './client.ts';
import { sharedStream, type StreamOptions, type StreamSnapshot } from './stream.ts';
import type { Topic } from './topics.ts';

const RealtimeContext = createContext<RealtimeClient | null>(null);

/** Provides the app's `RealtimeClient` to the hooks below. */
export function RealtimeProvider(props: {
  client: RealtimeClient;
  children?: ReactNode;
}): ReactNode {
  return createElement(RealtimeContext.Provider, { value: props.client }, props.children);
}

/** The client of the nearest `RealtimeProvider`. */
export function useRealtimeClient(): RealtimeClient {
  const client = useOptionalRealtimeClient();
  if (!client) throw new Error('useRealtimeClient must be used inside a RealtimeProvider');
  return client;
}

/** The nearest realtime client, or undefined when the component has no provider. */
export function useOptionalRealtimeClient(): RealtimeClient | undefined {
  return useContext(RealtimeContext) ?? undefined;
}

/** The connection state (`status`, `downSince`); re-renders when it changes. */
export function useConnectionState(): ConnectionState {
  const client = useRealtimeClient();
  // Stable per client: a fresh bound function each render would resubscribe every render.
  const store = useMemo(
    () => ({ subscribe: client.onState.bind(client), getSnapshot: client.getState.bind(client) }),
    [client],
  );
  return useSyncExternalStore(store.subscribe, store.getSnapshot);
}

/**
 * The chunks of a stream topic, ordered and de-duplicated by offset. A `gap` is repaired through
 * `fetchRange`; the topic is released on unmount. All consumers of a topic share one buffer
 * that lives as long as the subscription, 30 s linger included, so a second consumer or a
 * remount sees the existing chunks and status. A consumer whose `from` is earlier than the
 * buffer's first offset gets the missing range through its `fetchRange`.
 */
export function useStream<T = unknown>(
  topic: Topic,
  options: StreamOptions<T> = {},
): StreamSnapshot<T> {
  const client = useRealtimeClient();
  const store = useMemo(
    () => sharedStream<T>(client, topic, options),
    // One buffer per topic is shared by all consumers (also across the 30 s linger);
    // `fetchRange` is kept current below.
    // eslint-disable-next-line react-hooks/exhaustive-deps
    [client, topic],
  );
  useEffect(() => {
    store.setOptions(options);
    store.requestFrom(options.from);
  });
  return useSyncExternalStore(store.subscribe, store.getSnapshot);
}
