import {
  entityQueryOptions,
  listQueryOptions,
  moduleRequest,
  type ModuleId,
} from '@wrapt/plugin-web-sdk';
import { unwrap } from '@wrapt/plugin-web-sdk/api';

export const MODULE = 'acme_counters' satisfies ModuleId;

export interface Counter {
  key: string;
  version: number;
  title: string;
  value: number;
  /** The task that the counter belongs to. */
  task: string | null;
}

export const counterQuery = (key: string) =>
  entityQueryOptions<typeof MODULE, Counter>({
    module: MODULE,
    ref: key,
    fetch: (signal) => moduleRequest<Counter>('GET', `/api/v1/counters/${key}`, { signal }),
  });

export const countersQuery = (task?: string) =>
  listQueryOptions<{ items: Counter[] }>({
    module: MODULE,
    collection: 'counters',
    params: { task },
    fetch: (signal) =>
      moduleRequest<{ items: Counter[] }>('GET', '/api/v1/counters', { query: { task }, signal }),
  });

export async function raise(key: string): Promise<Counter> {
  return unwrap(await moduleRequest<Counter>('POST', `/api/v1/counters/${key}:raise`));
}
