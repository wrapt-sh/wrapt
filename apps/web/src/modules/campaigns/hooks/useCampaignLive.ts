import { useQuery } from '@tanstack/react-query';
import { useEffect, useRef } from 'react';
import {
  campaignQuery,
  campaignTasksWatchQuery,
  campaignWatchQuery,
  invalidateCampaignChildren,
  invalidateCampaignTasks,
} from '../api';

/*
 * Realtime for the campaign page (plan R2). The entity and the lists refresh by their own topics
 * (`entity:<key>`, `collection:campaigns`), but the panels are separate reads: goals, links,
 * spend, readouts and the comments. A change event of the campaign refetches the entity, and
 * when it has been read again (its `dataUpdatedAt` moved) every child read is invalidated, so
 * another person's spend entry or link never leaves the panels stale under a fresh header.
 *
 * The task index fills asynchronously from task events and has no topic of its own.
 * `campaignTasksWatchQuery` sits on `collection:tasks`, so a `change` frame refetches it; when it
 * has been read again the campaign's `tasks` read is invalidated. A first load is not a change.
 *
 * Lead and readout writes emit events with an unchanged campaign version, so the entity read
 * above may never move. `campaignWatchQuery` sits on `collection:campaigns` and is refetched by
 * the `change` frame whatever the version; when it has been read again every child read
 * (measurement, funnel, leads, aliases, readouts, the shared unmapped queue) is invalidated.
 */
export function useCampaignLive(key: string): void {
  const entity = useQuery(campaignQuery(key));
  const seenEntity = useRef<{ key: string; at: number } | undefined>(undefined);
  const entityAt = entity.dataUpdatedAt;
  useEffect(() => {
    if (entityAt === 0) return;
    const before = seenEntity.current;
    seenEntity.current = { key, at: entityAt };
    if (before === undefined || before.key !== key || before.at === entityAt) return;
    void invalidateCampaignChildren(key);
  }, [key, entityAt]);

  const watch = useQuery(campaignTasksWatchQuery(key));
  const seen = useRef<{ key: string; at: number } | undefined>(undefined);
  const at = watch.dataUpdatedAt;
  useEffect(() => {
    if (at === 0) return;
    const before = seen.current;
    seen.current = { key, at };
    if (before === undefined || before.key !== key || before.at === at) return;
    void invalidateCampaignTasks(key);
  }, [key, at]);

  const campaignWatch = useQuery(campaignWatchQuery(key));
  const seenWatch = useRef<{ key: string; at: number } | undefined>(undefined);
  const watchAt = campaignWatch.dataUpdatedAt;
  useEffect(() => {
    if (watchAt === 0) return;
    const before = seenWatch.current;
    seenWatch.current = { key, at: watchAt };
    if (before === undefined || before.key !== key || before.at === watchAt) return;
    void invalidateCampaignChildren(key);
  }, [key, watchAt]);
}
