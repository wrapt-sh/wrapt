import {
  entityQueryOptions,
  listQueryOptions,
  moduleRequest,
  type ModuleId,
} from '@wrapt/plugin-web-sdk';
import { unwrap } from '@wrapt/plugin-web-sdk/api';

export const MODULE = 'counters' satisfies ModuleId;

export interface Counter {
  key: string;
  name: string;
  value: number;
  project_id: string | null;
}
export interface CounterList {
  items: Counter[];
}

const list = (signal: AbortSignal) =>
  moduleRequest<CounterList>('GET', '/api/v1/counters', { signal });

export const countersQuery = () =>
  listQueryOptions<CounterList>({ module: MODULE, collection: 'counters', fetch: list });

/** For chips and links to a counter. The plugin's API has no call for one of them. */
export const counterQuery = (key: string) =>
  entityQueryOptions<typeof MODULE, Counter & { version: number }>({
    module: MODULE,
    ref: key,
    fetch: async (signal) => {
      const answer = await list(signal);
      const found = unwrap(answer).items.find((counter) => counter.key === key);
      if (!found) throw new Error(`There is no counter ${key}`);
      return { data: { ...found, version: 1 }, response: answer.response };
    },
  });

/** The server adds a moment later. */
export async function addTo(key: string, amount: number): Promise<void> {
  unwrap(await moduleRequest('POST', `/api/v1/counters/${key}:add`, { body: { amount } }));
}
