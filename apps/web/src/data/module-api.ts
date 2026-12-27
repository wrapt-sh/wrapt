import type { FetchResultLike } from '@wrapt/api-client/query';
import { release } from '@/release';
import {
  createAppApi,
  type HttpMethod,
  type PlatformApi,
  type PlatformPath,
  type RequestOptions,
} from './api';

/**
 * The transport modules use (SDK `moduleRequest`). It is the shell's own `createAppApi` request,
 * so a module's call behaves like a platform call: `Harness-Client: web/<release>`, the CSRF
 * header on unsafe methods, an `Idempotency-Key` on every mutation (kept across retries when
 * given), merge-patch for PATCH, and the one-shot 401 callback that signs the user in again.
 *
 * Boot installs the shell's API with `setModuleApi`; before that (tests, stories) a default one
 * over the app's session store is made on first use.
 */
let current: PlatformApi | undefined;

export function setModuleApi(api: PlatformApi | undefined): void {
  current = api;
}

export function moduleRequest<T>(
  method: HttpMethod,
  path: PlatformPath,
  options?: RequestOptions,
): Promise<FetchResultLike<T>> {
  current ??= createAppApi({ release });
  return current.request<T>(method, path, options);
}
