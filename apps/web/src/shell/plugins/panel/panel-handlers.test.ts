import { HostError } from '@wrapt/plugin-panel-sdk/host';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { createStubApi, type RequestOptions } from '@/data/api';
import { mockBootstrap } from '@/shell/mocks/user';
import { initProjects, resetProjects, setCommittedSlug } from '@/shell/projects/store';
import { createPanelHandlers, MAX_PANEL_HEIGHT, MIN_PANEL_HEIGHT } from './panel-handlers';

interface Reply {
  status: number;
  data?: unknown;
}

const ITEM = '/api/v1/plugins/{id}/panel-data/{collection}/{key}';
const LIST = '/api/v1/plugins/{id}/panel-data/{collection}';

const DOC = {
  collection: 'scores',
  key: 'lead-1',
  doc: { score: 91 },
  version: 3,
  project_id: '019a0000-0000-7000-8000-000000000001',
  subject_user_id: null,
  created_at: '2026-11-24T09:00:00Z',
  updated_at: '2026-11-24T10:00:00Z',
};

function setup(reply: Reply = { status: 200, data: DOC }) {
  const request = vi.fn<
    (method: string, path: string, options?: RequestOptions) => Promise<unknown>
  >(() => {
    if (reply.status < 400) {
      return Promise.resolve({
        data: reply.data,
        response: new Response(null, { status: reply.status }),
      });
    }
    return Promise.resolve({
      error: {
        type: 'about:blank',
        title: 'secret-detail-from-the-server',
        status: reply.status,
        code: 'x',
      },
      response: new Response(null, { status: reply.status }),
    });
  });
  const deps = {
    plugin: 'acme.scoring',
    api: createStubApi({ request: request as never }),
    getTheme: vi.fn(() => 'dark' as const),
    setHeight: vi.fn<(height: number) => void>(),
    navigate: vi.fn<(path: string) => void>(),
    onRequest: vi.fn(),
  };
  return { request, deps, handlers: createPanelHandlers(deps) };
}

function withProjects(isolation: boolean): void {
  initProjects({
    ...mockBootstrap,
    isolation,
    projects: [
      {
        id: '019a0000-0000-7000-8000-000000000001',
        slug: 'alpha',
        name: 'Alpha',
        role: 'member',
        modules: [],
      },
    ],
  });
  if (isolation) setCommittedSlug('alpha');
}

beforeEach(() => {
  resetProjects();
});
afterEach(() => {
  resetProjects();
});

describe('theme.get and project.get', () => {
  it('answers the current theme', async () => {
    const { handlers, deps } = setup();
    await expect(handlers['theme.get'](undefined)).resolves.toBe('dark');
    expect(deps.onRequest).toHaveBeenCalledTimes(1);
  });

  it('answers null for the project while isolation is off', async () => {
    withProjects(false);
    const { handlers } = setup();
    await expect(handlers['project.get'](undefined)).resolves.toBeNull();
  });

  it('answers the current project with id, slug and name only while isolation is on', async () => {
    withProjects(true);
    const { handlers } = setup();
    await expect(handlers['project.get'](undefined)).resolves.toEqual({
      id: '019a0000-0000-7000-8000-000000000001',
      slug: 'alpha',
      name: 'Alpha',
    });
  });
});

describe('resize', () => {
  it('sets the height, rounded and clamped', async () => {
    const { handlers, deps } = setup();
    await handlers.resize({ height: 300.4 });
    await handlers.resize({ height: 10 });
    await handlers.resize({ height: 99999 });
    expect(deps.setHeight.mock.calls).toEqual([[300], [MIN_PANEL_HEIGHT], [MAX_PANEL_HEIGHT]]);
    expect(MIN_PANEL_HEIGHT).toBe(120);
    expect(MAX_PANEL_HEIGHT).toBe(4000);
  });

  it.each([[undefined], [{}], [{ height: '300' }], [{ height: Number.NaN }], ['300']])(
    'refuses %j with bad_message',
    async (payload) => {
      const { handlers, deps } = setup();
      await expect(handlers.resize(payload)).rejects.toMatchObject({ code: 'bad_message' });
      expect(deps.setHeight).not.toHaveBeenCalled();
    },
  );
});

describe('navigate', () => {
  it('navigates to a Wrapt path', async () => {
    const { handlers, deps } = setup();
    await handlers.navigate({ path: '/tasks/T-1' });
    expect(deps.navigate).toHaveBeenCalledWith('/tasks/T-1');
  });

  it.each([
    ['https://evil.example/x'],
    ['//evil.example'],
    ['javascript:alert(1)'],
    ['/a/../../b'],
    [''],
  ])('refuses %j with forbidden_path', async (path) => {
    const { handlers, deps } = setup();
    const outcome = handlers.navigate({ path });
    await expect(outcome).rejects.toBeInstanceOf(HostError);
    await expect(outcome).rejects.toMatchObject({ code: 'forbidden_path' });
    expect(deps.navigate).not.toHaveBeenCalled();
  });

  it('refuses a payload without a path', async () => {
    const { handlers, deps } = setup();
    await expect(handlers.navigate({})).rejects.toMatchObject({ code: 'forbidden_path' });
    expect(deps.navigate).not.toHaveBeenCalled();
  });
});

describe('data.*', () => {
  it('reads one document through the panel-data route with the project', async () => {
    withProjects(true);
    const { handlers, request } = setup();
    const result = await handlers['data.get']({ collection: 'scores', key: 'lead-1' });
    expect(request).toHaveBeenCalledTimes(1);
    const [method, path, options] = request.mock.calls[0] ?? [];
    expect(method).toBe('GET');
    expect(path).toBe(ITEM);
    expect(options?.pathParams).toEqual({
      id: 'acme.scoring',
      collection: 'scores',
      key: 'lead-1',
    });
    expect(options?.query).toEqual({ project: 'alpha' });
    // The project id and the subject person stay on the host.
    expect(result).toEqual({
      collection: 'scores',
      key: 'lead-1',
      doc: { score: 91 },
      version: 3,
      updated_at: '2026-11-24T10:00:00Z',
    });
  });

  it('sends no project while isolation is off', async () => {
    withProjects(false);
    const { handlers, request } = setup();
    await handlers['data.get']({ collection: 'scores', key: 'lead-1' });
    expect(request.mock.calls[0]?.[2]?.query).toEqual({});
  });

  it('writes with a merge patch of the document and the version from ifMatch', async () => {
    withProjects(true);
    const { handlers, request } = setup();
    await handlers['data.put']({
      collection: 'scores',
      key: 'lead-1',
      doc: { score: 92 },
      ifMatch: '"3"',
    });
    const [method, path, options] = request.mock.calls[0] ?? [];
    expect(method).toBe('PATCH');
    expect(path).toBe(ITEM);
    expect(options?.body).toEqual({ doc: { score: 92 } });
    expect(options?.ifMatch).toBe('"3"');
    expect(options?.query).toEqual({ project: 'alpha' });
  });

  it('deletes with the version from ifMatch', async () => {
    const { handlers, request } = setup({ status: 204 });
    await handlers['data.delete']({ collection: 'scores', key: 'lead-1', ifMatch: '"3"' });
    const [method, path, options] = request.mock.calls[0] ?? [];
    expect(method).toBe('DELETE');
    expect(path).toBe(ITEM);
    expect(options?.ifMatch).toBe('"3"');
  });

  it('lists a page with the cursor and the limit', async () => {
    withProjects(true);
    const { handlers, request } = setup({
      status: 200,
      data: { items: [DOC], next_cursor: 'c2' },
    });
    const result = await handlers['data.list']({ collection: 'scores', cursor: 'c1', limit: 20 });
    const [method, path, options] = request.mock.calls[0] ?? [];
    expect(method).toBe('GET');
    expect(path).toBe(LIST);
    expect(options?.pathParams).toEqual({ id: 'acme.scoring', collection: 'scores' });
    expect(options?.query).toEqual({ project: 'alpha', cursor: 'c1', limit: 20 });
    expect(result).toEqual({
      items: [
        {
          collection: 'scores',
          key: 'lead-1',
          doc: { score: 91 },
          version: 3,
          updated_at: '2026-11-24T10:00:00Z',
        },
      ],
      next_cursor: 'c2',
    });
  });

  it('only ever calls a panel-data path', async () => {
    const { handlers, request } = setup();
    await handlers['data.get']({ collection: 'scores', key: 'k' });
    await handlers['data.put']({ collection: 'scores', key: 'k', doc: 1 });
    await handlers['data.delete']({ collection: 'scores', key: 'k' });
    request.mockResolvedValueOnce({
      data: { items: [DOC], next_cursor: null },
      response: new Response(null, { status: 200 }),
    });
    await handlers['data.list']({ collection: 'scores' });
    expect(request.mock.calls).toHaveLength(4);
    for (const call of request.mock.calls) expect(call[1]).toContain('/panel-data/');
  });

  it.each([
    [404, 'not_found'],
    [409, 'conflict'],
    [412, 'conflict'],
    [403, 'unavailable'],
    [500, 'unavailable'],
  ])('maps HTTP %i to %s and never forwards the response body', async (status, code) => {
    const { handlers } = setup({ status });
    const error = await handlers['data.get']({ collection: 'scores', key: 'k' }).catch(
      (e: unknown) => e,
    );
    if (!(error instanceof HostError)) throw new Error('expected a HostError');
    expect(error.code).toBe(code);
    expect(error.message).not.toContain('secret-detail');
  });

  it('answers unavailable when the request itself fails', async () => {
    const { deps } = setup();
    const failing = createPanelHandlers({
      ...deps,
      api: createStubApi({ request: () => Promise.reject(new Error('offline')) }),
    });
    await expect(failing['data.get']({ collection: 'scores', key: 'k' })).rejects.toMatchObject({
      code: 'unavailable',
    });
  });

  it.each([
    [{ collection: '../x', key: 'k' }],
    [{ collection: 'scores', key: '..' }],
    [{ collection: 'scores', key: 'a/b' }],
    [{ collection: 'scores' }],
    [undefined],
  ])('refuses %j with bad_message and sends nothing', async (payload) => {
    const { handlers, request } = setup();
    await expect(handlers['data.get'](payload)).rejects.toMatchObject({ code: 'bad_message' });
    expect(request).not.toHaveBeenCalled();
  });

  it('puts no credential in anything it returns', async () => {
    withProjects(true);
    const { handlers } = setup({ status: 200, data: { items: [DOC], next_cursor: null } });
    const results = [
      await handlers['data.get']({ collection: 'scores', key: 'k' }),
      await handlers['data.list']({ collection: 'scores' }),
    ];
    expect(JSON.stringify(results)).not.toMatch(/token|authorization|cookie|csrf/i);
  });
});
