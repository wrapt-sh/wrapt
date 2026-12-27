import { newIdempotencyKey, unwrap } from '@wrapt/api-client/query';
import {
  fromPortable,
  PORTABLE_FORMAT,
  PORTABLE_VERSION,
  readAllItems,
  type BoardItem,
} from '@wrapt/board-engine';
import * as Y from 'yjs';
import { auxQueryOptions, moduleRequest, type PlatformPath } from '@/shell/sdk';
import type {
  BoardVersion,
  BoardVersionDetail,
  BoardVersionList,
  CreateVersionBody,
  RestoreOutcome,
} from './types';

/*
 * Versions over the generated client paths. Errors are thrown as the data layer's `ApiError` (as
 * `requests.ts` does).
 */

const VERSIONS = '/api/v1/boards/{key}/versions' satisfies PlatformPath;
const VERSION = '/api/v1/boards/{key}/versions/{id}' satisfies PlatformPath;
const RESTORE = '/api/v1/boards/{key}/versions/{id}:restore' satisfies PlatformPath;

/** `['boards', 'aux', 'versions', ref]`: `GET /api/v1/boards/{key}/versions` (newest first). */
export const versionsQuery = (ref: string) =>
  auxQueryOptions<BoardVersionList>({
    module: 'boards',
    name: 'versions',
    params: ref,
    fetch: (signal) =>
      moduleRequest<BoardVersionList>('GET', VERSIONS, { pathParams: { key: ref }, signal }),
  });

/**
 * The engine items of a version's portable item JSON, in the engine's own converter (`fromPortable`
 * into a scratch document). Throws a `PortableError` when the payload is not acceptable.
 */
export function portableToItems(items: readonly unknown[]): BoardItem[] {
  const doc = new Y.Doc();
  fromPortable(
    doc,
    { format: PORTABLE_FORMAT, version: PORTABLE_VERSION, items },
    { mode: 'copy', now: 0, by: 'version-preview' },
  );
  return readAllItems(doc);
}

/**
 * `['boards', 'aux', 'version', { ref, id }]`: `GET /api/v1/boards/{key}/versions/{id}`, the saved
 * items of one version (portable item JSON; `portableToItems` makes engine items of them).
 */
export const versionDetailQuery = (ref: string, id: string) =>
  auxQueryOptions<BoardVersionDetail>({
    module: 'boards',
    name: 'version',
    params: { ref, id },
    fetch: (signal) =>
      moduleRequest<BoardVersionDetail>('GET', VERSION, { pathParams: { key: ref, id }, signal }),
  });

/** `POST /api/v1/boards/{key}/versions`: saves the document under a name (201). */
export async function saveVersion(
  ref: string,
  label: string,
  idempotencyKey: string = newIdempotencyKey(),
): Promise<BoardVersion> {
  const body: CreateVersionBody = { label: label.trim() };
  return unwrap(
    await moduleRequest<BoardVersion>('POST', VERSIONS, {
      pathParams: { key: ref },
      body,
      idempotencyKey,
    }),
  );
}

/** `DELETE /api/v1/boards/{key}/versions/{id}` (204). */
export async function deleteVersion(
  ref: string,
  id: string,
  idempotencyKey: string = newIdempotencyKey(),
): Promise<void> {
  unwrap(
    await moduleRequest<undefined>('DELETE', VERSION, {
      pathParams: { key: ref, id },
      idempotencyKey,
    }),
  );
}

/** `POST /api/v1/boards/{key}/versions/{id}:restore`: one forward change of the live document. */
export async function restoreVersion(
  ref: string,
  id: string,
  idempotencyKey: string = newIdempotencyKey(),
): Promise<RestoreOutcome> {
  return unwrap(
    await moduleRequest<RestoreOutcome>('POST', RESTORE, {
      pathParams: { key: ref, id },
      idempotencyKey,
    }),
  );
}
