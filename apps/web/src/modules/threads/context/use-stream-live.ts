import { useOptionalRealtimeClient } from '@wrapt/api-client/realtime/react';
import { useSyncExternalStore } from 'react';

const noop = (): void => undefined;
const never = (): (() => void) => noop;
const down = (): boolean => false;

/**
 * Whether the realtime socket is open. False without a `RealtimeProvider` and while the socket
 * is connecting, down or in fallback polling: then the chat history is not kept live.
 */
export function useStreamLive(): boolean {
  const client = useOptionalRealtimeClient();
  return useSyncExternalStore(
    client ? client.onState.bind(client) : never,
    client ? () => client.getState().status === 'open' : down,
  );
}
