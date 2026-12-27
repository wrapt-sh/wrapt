import { useOptionalRealtimeClient } from '@wrapt/api-client/realtime/react';
import { parseQueryKey } from '@wrapt/api-client/query';
import { useEffect } from 'react';
import { invalidateQueries } from '@/shell/sdk';

/*
 * The results and the checklist are auxiliary reads keyed by the experiment's `version`, but the
 * scheduled refresh writes snapshots and opens or resolves alerts without moving that version
 * (`ab.result.refreshed`, `ab.alert.opened|resolved`). The realtime bridge maps only entities and
 * lists to topics, so an open detail listens for those change frames itself (its entity topic is
 * already subscribed) and reads the experiment's auxiliary queries again.
 */

/** Whether a change frame says the experiment's results or alerts moved. */
export function isAbResultEvent(frame: { ref: string; event_type?: string }, key: string): boolean {
  return (
    frame.ref.toUpperCase() === key.toUpperCase() &&
    /^ab\.(result|alert)\./.test(frame.event_type ?? '')
  );
}

/** Reads the results, checklist and alerts of `key` again whenever its result or alert events arrive. */
export function useAbLiveReads(key: string): void {
  const client = useOptionalRealtimeClient();
  useEffect(() => {
    if (!client) return undefined;
    return client.onFrame('change', (frame) => {
      if (!isAbResultEvent(frame, key)) return;
      void invalidateQueries({
        predicate: (query) => {
          const k = parseQueryKey(query.queryKey);
          if (k?.module !== 'ab' || k.kind !== 'aux') return false;
          if (k.name !== 'results' && k.name !== 'checklist') return false;
          return (
            (k.params as { key?: string } | undefined)?.key?.toUpperCase() === key.toUpperCase()
          );
        },
      });
    });
  }, [client, key]);
}
