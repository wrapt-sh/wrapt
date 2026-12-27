import { useQuery, useQueryClient, type QueryClient } from '@tanstack/react-query';
import { unwrap } from '@wrapt/api-client/query';
import { auxQueryOptions, moduleRequest, seedQuery } from '@/shell/sdk';
import { optionsQuery } from '../api';
import type { ThreadOptions } from '../types';

/*
 * The check of OpenCode's models on this computer when a person starts a thread (OS5d-1 D2). The
 * server asks OpenCode and answers at once with its last list; this asks again until the check has
 * ended and writes every answer into the options, so the menu never waits and never empties.
 */

const QUICK_MS = 1000;
const QUICK_FOR_MS = 15_000;
const SLOW_MS = 5000;
/** The server calls a check lost after 75 seconds; the client stops asking then too. */
const GIVE_UP_MS = 75_000;

export interface OpencodeCheck {
  state: 'running' | 'done' | 'failed';
  again: () => void;
}

const wait = (ms: number, signal: AbortSignal): Promise<void> =>
  new Promise((resolve, reject) => {
    const stop = (): void => {
      clearTimeout(timer);
      reject(new DOMException('The check was stopped', 'AbortError'));
    };
    const timer = setTimeout(() => {
      signal.removeEventListener('abort', stop);
      resolve();
    }, ms);
    signal.addEventListener('abort', stop, { once: true });
  });

/** One check: starts it, then reads the options until it has ended, and keeps each answer. */
const checkQuery = (client: QueryClient) =>
  auxQueryOptions<'done' | 'failed'>({
    module: 'threads',
    name: 'options.check',
    fetch: async (signal) => {
      const ask = async (start: boolean) => {
        const result = await moduleRequest<ThreadOptions>('GET', '/api/v1/threads/options', {
          ...(start ? { query: { check: 'opencode' } } : {}),
          signal,
        });
        const options = unwrap(result);
        seedQuery(client, optionsQuery().queryKey, options);
        // An older server names no check: nothing runs there.
        const state = options.agents.find((a) => a.agent === 'opencode')?.host?.check ?? 'done';
        return { state, response: result.response };
      };
      const started = Date.now();
      let { state, response } = await ask(true);
      while (state === 'running') {
        const waited = Date.now() - started;
        if (waited >= GIVE_UP_MS) return { data: 'failed', response };
        await wait(waited < QUICK_FOR_MS ? QUICK_MS : SLOW_MS, signal);
        ({ state, response } = await ask(false));
      }
      return { data: state, response };
    },
  });

/** Checks while `active`: when it turns on, and again on `again`, which joins a check that runs. */
export function useOpencodeCheck(active: boolean): OpencodeCheck {
  const check = useQuery({
    ...checkQuery(useQueryClient()),
    enabled: active,
    retry: false,
    // Every time a person starts a thread; the server runs one at a time and skips a fresh list.
    staleTime: 0,
    refetchOnWindowFocus: false,
    refetchOnReconnect: false,
  });
  return {
    state: check.isFetching ? 'running' : check.isError ? 'failed' : (check.data ?? 'done'),
    again: () => {
      void check.refetch({ cancelRefetch: false });
    },
  };
}
