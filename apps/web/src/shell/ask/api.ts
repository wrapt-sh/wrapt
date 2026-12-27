import type { Paths } from '@wrapt/api-client/client';
import { auxKey, unwrap } from '@wrapt/api-client/query';
import type { PlatformApi } from '@/data/api';
import { auxQueryOptions } from '@/data/bound-queries';

/*
 * Home's Ask over `/api/v1/asks` (ADR-0129 decision 10; HL2 as built). Browser sessions only; every
 * answer is `no-store`, and the queries below are not persisted (no manifest lists them), so a
 * question never reaches the browser's disk.
 */

// Indexed through the exported Paths: the generated DTOs, without copies.
export type Ask =
  Paths['/api/v1/asks/{id}']['get']['responses'][200]['content']['application/json'];
export type AskTurn = Ask['turns'][number];
export type AskStep = AskTurn['steps'][number];
export type AskState = Ask['state'];
export type AskList = Paths['/api/v1/asks']['get']['responses'][200]['content']['application/json'];
export type NewAskBody =
  Paths['/api/v1/asks']['post']['requestBody']['content']['application/json'];
export type NewTurnBody =
  Paths['/api/v1/asks/{id}/turns']['post']['requestBody']['content']['application/json'];

/** Five follow-ups per question: six turns (ADR-0129 decision 4). */
export const MAX_TURNS = 6;
/** A turn still running this long after it started reads as interrupted (ADR-0129 "As built"). */
export const INTERRUPTED_AFTER_MS = 150_000;
/** Recent questions (HL7 lists five; Home only keeps the list fresh). */
export const RECENT_LIMIT = 5;

/** `['shell','aux','ask', id]`: one ask. */
export const askKey = (id: string) => auxKey('shell', 'ask', id);
/** `['shell','aux','asks', {limit}]`: the person's recent questions. */
export const askListKey = () => auxKey('shell', 'asks', { limit: RECENT_LIMIT });

export function askQuery(api: PlatformApi, id: string) {
  return {
    ...auxQueryOptions<Ask>({
      module: 'shell',
      name: 'ask',
      params: id,
      fetch: (signal) =>
        api.request<Ask>('GET', '/api/v1/asks/{id}', { signal, pathParams: { id } }),
    }),
    // The notices, the reconnect and the timers below decide when to read again.
    staleTime: Infinity,
    retry: 1,
  };
}

export function askListQuery(api: PlatformApi) {
  return {
    ...auxQueryOptions<AskList>({
      module: 'shell',
      name: 'asks',
      params: { limit: RECENT_LIMIT },
      fetch: (signal) =>
        api.request<AskList>('GET', '/api/v1/asks', { signal, query: { limit: RECENT_LIMIT } }),
    }),
    gcTime: 0,
  };
}

export async function createAsk(api: PlatformApi, body: NewAskBody, key: string): Promise<Ask> {
  return unwrap(await api.request<Ask>('POST', '/api/v1/asks', { body, idempotencyKey: key }));
}

export async function followUpAsk(
  api: PlatformApi,
  id: string,
  body: NewTurnBody,
  key: string,
): Promise<Ask> {
  return unwrap(
    await api.request<Ask>('POST', '/api/v1/asks/{id}/turns', {
      body,
      idempotencyKey: key,
      pathParams: { id },
    }),
  );
}

export async function cancelAsk(api: PlatformApi, id: string): Promise<void> {
  unwrap(await api.request<null>('POST', '/api/v1/asks/{id}:cancel', { pathParams: { id } }));
}

/** The last turn of an ask. */
export const lastTurn = (ask: Ask | undefined): AskTurn | undefined => ask?.turns.at(-1);
