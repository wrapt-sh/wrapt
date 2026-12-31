import type { FetchResultLike } from '@wrapt/api-client/query';
import type { HttpMethod, PlatformPath, RequestOptions } from '@/data/api';
import { moduleRequest as request } from '@/data/module-api';

/** A path of the server. A plugin's own paths are not in the app's API description. */
export type ApiPath = PlatformPath | `/api/v1/${string}`;

/** Sends a request like the app's own: signed in, with CSRF and `Idempotency-Key` headers. */
export const moduleRequest = request as <T>(
  method: HttpMethod,
  path: ApiPath,
  options?: RequestOptions,
) => Promise<FetchResultLike<T>>;
