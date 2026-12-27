import { useQuery } from '@tanstack/react-query';
import { useEffect, useRef } from 'react';
import { poolBucketsQuery, threadListQuery } from '../api';
import { inProject, useThreadProject } from '../hooks/use-thread-project';
import { invalidatePool } from './invalidation';
import { OPEN_PAGE_LIMIT, POOL_POLL_MS } from '../slot-data';

/**
 * The shared accounts. Leases move with threads, so the list is refetched whenever the open
 * threads change (that list is refreshed by `collection:threads`), and every 30 s as the fallback
 * (`threads.bucket.status_changed` has no topic; AG6b D4). The thread list is per project, so it
 * is read only where the shell knows a project; Admin has none, and a read without one is refused.
 */
export function usePoolBuckets() {
  const project = useThreadProject();
  const open = useQuery({
    ...threadListQuery({ group: 'open', limit: OPEN_PAGE_LIMIT, ...inProject(project) }),
    enabled: project !== undefined,
  });
  const buckets = useQuery({ ...poolBucketsQuery(), refetchInterval: POOL_POLL_MS });
  const seen = useRef(open.dataUpdatedAt);
  useEffect(() => {
    if (open.dataUpdatedAt === seen.current) return;
    const first = seen.current === 0;
    seen.current = open.dataUpdatedAt;
    if (!first) void invalidatePool();
  }, [open.dataUpdatedAt]);
  return buckets;
}
