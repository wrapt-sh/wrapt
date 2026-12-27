/**
 * `PlatformPaths`: the endpoints the SPA calls that the server's OpenAPI document does not
 * contain yet, in the shape openapi-typescript 7 emits. None today (the Threads routes were the
 * last ones, deleted by AG6b Group H). Add a path here only while the server lacks it; the drift
 * test forces it out as soon as the generated document gains it.
 */
import type { Client } from 'openapi-fetch';
import type { paths } from '../generated/schema.ts';

export type PlatformPaths = object;

/** The paths of `PlatformPaths`, for the drift test and the MSW path check. */
export const PROVISIONAL_PATHS = [] as const satisfies readonly (keyof PlatformPaths)[];

/**
 * Types the generated paths with the provisional ones added. No cast: the client is the same
 * object, so the middleware and the base URL are shared.
 */
export function withPlatformPaths(client: Client<paths>): Client<paths & PlatformPaths> {
  return client;
}
