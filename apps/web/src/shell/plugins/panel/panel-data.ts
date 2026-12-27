import type { FetchResultLike } from '@wrapt/api-client/query';
import type { Paths } from '@wrapt/api-client/client';
import { HostError, type HostHandler } from '@wrapt/plugin-panel-sdk/host';
import type { PlatformApi } from '@/data/api';

const ITEM = '/api/v1/plugins/{id}/panel-data/{collection}/{key}' as const;
const LIST = '/api/v1/plugins/{id}/panel-data/{collection}' as const;

type DataDoc = Paths[typeof ITEM]['get']['responses'][200]['content']['application/json'];
type DataPage = Paths[typeof LIST]['get']['responses'][200]['content']['application/json'];

/** A collection name or a document key: no slash, never `.` or `..` (it goes into the path). */
const NAME = /^[A-Za-z0-9][A-Za-z0-9_.-]{0,63}$/;
const MAX_LIMIT = 200;
const MAX_TEXT = 512;

/** What a panel gets of a document: never the project id or the person the plugin attached. */
export interface PanelDoc {
  collection: string;
  key: string;
  doc: unknown;
  version: number;
  updated_at: string;
}

export type PanelDataType = 'data.get' | 'data.put' | 'data.delete' | 'data.list';

const isObject = (value: unknown): value is Record<string, unknown> =>
  typeof value === 'object' && value !== null && !Array.isArray(value);

const bad = (message: string) => new HostError('bad_message', message);

function nameOf(value: unknown, what: string): string {
  if (typeof value !== 'string' || !NAME.test(value)) throw bad(`Invalid ${what}.`);
  return value;
}

function textOf(value: unknown, what: string): string | undefined {
  if (value === undefined) return undefined;
  if (typeof value !== 'string' || value.length > MAX_TEXT) throw bad(`Invalid ${what}.`);
  return value;
}

function payloadOf(payload: unknown): Record<string, unknown> {
  if (!isObject(payload)) throw bad('The request has no payload.');
  return payload;
}

/** The HostError for an HTTP status: only the code is mapped, a response body is never read. */
function failure(status: number): HostError {
  if (status === 404) return new HostError('not_found', 'The document does not exist.');
  if (status === 409 || status === 412) {
    return new HostError('conflict', 'The document changed. Read it again.');
  }
  return new HostError('unavailable', 'The data could not be reached.');
}

async function call<T>(send: () => Promise<FetchResultLike<T>>): Promise<T | undefined> {
  let result: FetchResultLike<T>;
  try {
    result = await send();
  } catch {
    throw new HostError('unavailable', 'The data could not be reached.');
  }
  if (!result.response.ok) throw failure(result.response.status);
  return result.data;
}

function present<T>(value: T | undefined): T {
  if (value === undefined) throw new HostError('unavailable', 'The data could not be reached.');
  return value;
}

function panelDoc(doc: DataDoc): PanelDoc {
  return {
    collection: doc.collection,
    key: doc.key,
    doc: doc.doc,
    version: doc.version,
    updated_at: doc.updated_at,
  };
}

/**
 * The `data.*` requests of a panel (PL8-2, A10): each goes to `/api/v1/plugins/{id}/panel-data/...`
 * through the app's API, so it carries the viewer's own session and nothing else, with the current
 * project while isolation is on. `data.put` is a merge patch (RFC 7396) of the stored document,
 * creating it when absent. Names are checked before they reach a path; an HTTP error becomes a
 * host error code (`not_found`, `conflict`, `unavailable`) and no body or header is forwarded.
 *
 * @param api The app's platform API.
 * @param plugin The plugin id; a panel can reach its own collections only.
 * @param projectSlug The project to send, read at request time.
 */
export function createPanelDataHandlers(
  api: PlatformApi,
  plugin: string,
  projectSlug: () => string | undefined,
): Record<PanelDataType, HostHandler> {
  const target = (payload: unknown) => {
    const body = payloadOf(payload);
    return {
      body,
      pathParams: {
        id: plugin,
        collection: nameOf(body['collection'], 'collection'),
        key: nameOf(body['key'], 'key'),
      },
    };
  };
  return {
    'data.get': async (payload) => {
      const { pathParams } = target(payload);
      const data = await call(() =>
        api.request<DataDoc>('GET', ITEM, { pathParams, query: { project: projectSlug() } }),
      );
      return panelDoc(present(data));
    },
    'data.put': async (payload) => {
      const { body, pathParams } = target(payload);
      if (!('doc' in body)) throw bad('The request has no document.');
      const ifMatch = textOf(body['ifMatch'], 'ifMatch');
      const data = await call(() =>
        api.request<DataDoc>('PATCH', ITEM, {
          pathParams,
          query: { project: projectSlug() },
          body: { doc: body['doc'] },
          ifMatch,
        }),
      );
      return panelDoc(present(data));
    },
    'data.delete': async (payload) => {
      const { body, pathParams } = target(payload);
      const ifMatch = textOf(body['ifMatch'], 'ifMatch');
      await call(() =>
        api.request<undefined>('DELETE', ITEM, {
          pathParams,
          query: { project: projectSlug() },
          ifMatch,
        }),
      );
      return null;
    },
    'data.list': async (payload) => {
      const body = payloadOf(payload);
      const collection = nameOf(body['collection'], 'collection');
      const cursor = textOf(body['cursor'], 'cursor');
      const rawLimit = body['limit'];
      if (rawLimit !== undefined && (typeof rawLimit !== 'number' || !Number.isFinite(rawLimit))) {
        throw bad('Invalid limit.');
      }
      const limit =
        rawLimit === undefined ? undefined : Math.min(Math.max(Math.trunc(rawLimit), 1), MAX_LIMIT);
      const data = await call(() =>
        api.request<DataPage>('GET', LIST, {
          pathParams: { id: plugin, collection },
          query: { project: projectSlug(), cursor, limit },
        }),
      );
      const page = present(data);
      return { items: page.items.map(panelDoc), next_cursor: page.next_cursor ?? null };
    },
  };
}
