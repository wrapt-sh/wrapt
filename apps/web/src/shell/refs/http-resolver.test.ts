import { ApiError } from '@wrapt/api-client/query';
import { describe, expect, it, vi } from 'vitest';
import { createAppApi } from '@/data/api';
import { createSessionStore } from '@/data/session';
import { createHttpRefResolver } from './http-resolver';
import { unavailableRef } from './types';

const server = (ref: string, over: Record<string, unknown> = {}) => ({
  ref,
  canonical_ref: ref,
  id: '0190a1b2-0000-7000-8000-000000000001',
  module: 'tasks',
  entity_type: 'task',
  title: 'Sample task',
  chip_state: 'in_progress',
  state: 'active',
  url: `/tasks/${ref}`,
  redirected_from: null,
  ...over,
});

function setup(
  respond: (request: Request) => Response | Promise<Response>,
  pluginOff?: (plugin: string) => boolean,
) {
  const seen: Request[] = [];
  const fetchMock = vi.fn(async (request: Request) => {
    seen.push(request);
    return respond(request);
  });
  const api = createAppApi({
    baseUrl: 'http://app.example',
    release: 'dev',
    session: createSessionStore(),
    fetch: fetchMock as unknown as typeof fetch,
  });
  return { resolver: createHttpRefResolver(api, pluginOff), seen, fetchMock };
}

describe('createHttpRefResolver (D25)', () => {
  it('asks GET /api/v1/refs/{ref} and maps an active answer', async () => {
    const { resolver, seen } = setup(() => Response.json(server('T-205')));
    const r = await resolver.resolve('T-205');
    expect(seen[0]?.method).toBe('GET');
    expect(seen[0]?.url).toBe('http://app.example/api/v1/refs/T-205');
    expect(r).toEqual({
      ref: 'T-205',
      canonical_ref: 'T-205',
      id: '0190a1b2-0000-7000-8000-000000000001',
      module: 'tasks',
      entity_type: 'task',
      title: 'Sample task',
      chip_state: 'in_progress',
      state: 'active',
      url: '/tasks/T-205',
    });
  });

  it('percent-encodes the ref including its slash and strips the anchor', async () => {
    const { resolver, seen } = setup(() => Response.json(server('L-3/run-42')));
    await resolver.resolve('L-3/run-42');
    expect(seen[0]?.url).toBe('http://app.example/api/v1/refs/L-3%2Frun-42');
    await resolver.resolve('T-205#b7f3');
    expect(seen[1]?.url).toBe('http://app.example/api/v1/refs/T-205');
    await resolver.resolve('M-9@01:40');
    expect(seen[2]?.url).toBe('http://app.example/api/v1/refs/M-9');
  });

  it.each(['active', 'archived', 'deleted', 'merged', 'restricted', 'unavailable'] as const)(
    'maps the %s state',
    async (state) => {
      const { resolver } = setup(() =>
        Response.json(
          server('T-1', {
            state,
            title: state === 'active' || state === 'archived' ? 'A title' : null,
          }),
        ),
      );
      const r = await resolver.resolve('T-1');
      expect(r.state).toBe(state);
      if (state === 'unavailable') expect(r).toEqual(unavailableRef('T-1'));
    },
  );

  it('keeps a merge survivor and an alias source', async () => {
    const merged = setup(() =>
      Response.json(server('C-12', { state: 'merged', canonical_ref: 'C-7', title: null })),
    );
    expect(await merged.resolver.resolve('C-12')).toMatchObject({
      state: 'merged',
      canonical_ref: 'C-7',
    });
    const alias = setup(() =>
      Response.json(server('T-9', { canonical_ref: 'T-205', redirected_from: 'T-9' })),
    );
    expect(await alias.resolver.resolve('T-9')).toMatchObject({
      canonical_ref: 'T-205',
      redirected_from: 'T-9',
    });
  });

  it('never invents a title or url for a restricted answer', async () => {
    const { resolver } = setup(() =>
      Response.json(server('C-41', { state: 'restricted', title: null, url: null, module: 'crm' })),
    );
    const r = await resolver.resolve('C-41');
    expect(r).toMatchObject({ state: 'restricted', title: null, url: null });
    expect(r).not.toHaveProperty('can_restore');
  });

  it('maps a 404 to the unavailable answer for the ref asked', async () => {
    const { resolver } = setup(() => new Response('{}', { status: 404 }));
    expect(await resolver.resolve('T-404')).toEqual(unavailableRef('T-404'));
  });

  it('answers unavailable for text that is no reference, without asking', async () => {
    const { resolver, fetchMock } = setup(() => Response.json({}));
    expect(await resolver.resolve('not a ref')).toEqual(unavailableRef('not a ref'));
    expect(fetchMock).not.toHaveBeenCalled();
  });

  it('throws an ApiError for a server failure', async () => {
    const { resolver } = setup(() => new Response('{}', { status: 500 }));
    await expect(resolver.resolve('T-1')).rejects.toBeInstanceOf(ApiError);
  });

  it('passes the abort signal through', async () => {
    const controller = new AbortController();
    const { resolver, seen } = setup(
      (request) =>
        new Promise<Response>((_resolve, reject) => {
          request.signal.addEventListener('abort', () => {
            reject(new DOMException('aborted', 'AbortError'));
          });
        }),
    );
    const pending = resolver.resolve('T-1', { signal: controller.signal });
    await vi.waitFor(() => {
      expect(seen).toHaveLength(1);
    });
    controller.abort();
    await expect(pending).rejects.toMatchObject({ name: 'AbortError' });
  });
});

describe('createHttpRefResolver with a plugin off (PL7)', () => {
  it('answers a MET ref as unavailable without a request while Product Analytics is off', async () => {
    const { resolver, fetchMock } = setup(
      () => Response.json(server('MET-3')),
      (plugin) => plugin === 'product-analytics',
    );
    expect(await resolver.resolve('MET-3')).toEqual(unavailableRef('MET-3'));
    expect(fetchMock).not.toHaveBeenCalled();
  });

  it('still asks the server for a MET ref while the plugin is enabled, and for other refs', async () => {
    const { resolver, fetchMock } = setup(
      () => Response.json(server('T-205')),
      () => false,
    );
    await resolver.resolve('MET-3');
    await resolver.resolve('T-205');
    expect(fetchMock).toHaveBeenCalledTimes(2);
  });

  it('answers an MC ref as unavailable without a request while Campaigns is off', async () => {
    const { resolver, fetchMock } = setup(
      () => Response.json(server('MC-4')),
      (plugin) => plugin === 'campaigns',
    );
    expect(await resolver.resolve('MC-4')).toEqual(unavailableRef('MC-4'));
    expect(fetchMock).not.toHaveBeenCalled();
  });

  it.each(['AB-13', 'FF-2'])(
    'answers %s as unavailable without a request while A/B Tests is off',
    async (ref) => {
      const { resolver, fetchMock } = setup(
        () => Response.json(server(ref)),
        (plugin) => plugin === 'ab-tests',
      );
      expect(await resolver.resolve(ref)).toEqual(unavailableRef(ref));
      expect(fetchMock).not.toHaveBeenCalled();
    },
  );

  it('still asks the server for AB and FF refs while the plugin is enabled', async () => {
    const { resolver, fetchMock } = setup(
      () => Response.json(server('AB-13')),
      (plugin) => plugin === 'product-analytics',
    );
    await resolver.resolve('AB-13');
    await resolver.resolve('FF-2');
    expect(fetchMock).toHaveBeenCalledTimes(2);
  });
});
