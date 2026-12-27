import { useNavigate, useParams } from '@tanstack/react-router';
import { useCurrentUser } from '@/shell/sdk';
import type { ThreadFilterParams } from '../api';
import type { ThreadSearch } from '../search-params';
import type { ThreadAgent } from '../types';
import { useThreadSearch } from './use-thread-search';

/** The list filter's keys in the URL (ADR-0026): they travel with the list between routes. */
export const FILTER_KEYS = ['owner', 'agent'] as const;

export interface ThreadFilter {
  /** Only the viewer's threads. */
  mine: boolean;
  /** The agent include-list; `undefined` means every agent. */
  agents: ThreadAgent[] | undefined;
  /** A filter is on (the button shows a dot). */
  filtered: boolean;
  /** What the list and counts queries send. */
  params: ThreadFilterParams;
  setMine: (mine: boolean) => void;
  /** Ticks or unticks one agent, given every agent id; the last ticked agent stays. */
  toggleAgent: (agent: ThreadAgent, all: readonly ThreadAgent[]) => void;
  only: (agent: ThreadAgent) => void;
  reset: () => void;
}

/** The list filter of the open route (`owner=me`, `agent=`), and its setters. */
export function useThreadFilter(): ThreadFilter {
  const search = useThreadSearch();
  const user = useCurrentUser();
  const navigate = useNavigate();
  const params = useParams({ strict: false });
  const key = typeof params.key === 'string' ? params.key : undefined;
  const mine = search.owner === 'me';
  const agents = search.agent;
  const update = (next: Pick<ThreadSearch, 'owner' | 'agent'>): void => {
    // Stays on the open route, as `useNewThread` does, keeping every other param.
    if (key === undefined) {
      void navigate({
        to: '/threads',
        search: (previous) => ({ ...previous, ...next }),
        replace: true,
      });
    } else {
      void navigate({
        to: '/threads/$key',
        params: { key },
        search: (previous) => ({ ...previous, ...next }),
        replace: true,
      });
    }
  };
  return {
    mine,
    agents,
    filtered: mine || agents !== undefined,
    params: {
      owner: mine ? user.id : undefined,
      agent: agents,
    },
    setMine: (value) => {
      update({ owner: value ? 'me' : undefined, agent: agents });
    },
    toggleAgent: (agent, all) => {
      const shown = agents ?? [...all];
      const ticked = shown.includes(agent);
      if (ticked && shown.length === 1) return;
      const next = ticked ? shown.filter((id) => id !== agent) : [...shown, agent];
      // Every agent ticked is the same as no filter.
      const everyone = all.every((id) => next.includes(id));
      update({
        owner: search.owner,
        agent: everyone ? undefined : all.filter((id) => next.includes(id)),
      });
    },
    only: (agent) => {
      update({ owner: search.owner, agent: [agent] });
    },
    reset: () => {
      update({ owner: undefined, agent: undefined });
    },
  };
}
