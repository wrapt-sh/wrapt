import { ApiError } from '@wrapt/api-client/query';
import { describe, expect, it, vi } from 'vitest';
import { createAppApi } from '@/data/api';
import { createSessionStore } from '@/data/session';
import { createHttpSearchProvider } from './http-search';

const hit = (ref: string, over: Record<string, unknown> = {}) => ({
  ref,
  kind: 'task',
  title: 'Pricing page',
  subtitle: null,
  snippet: 'about pricing',
  anchor: null,
  anchor_detail: null,
  highlights: { title: [[0, 7]], snippet: [[6, 13]] },
  chip: { status: 'in_progress' },
  more_anchors: [],
  score: 1.5,
  ...over,
});

function setup(respond: (request: Request) => Response | Promise<Response>) {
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
  return { provider: createHttpSearchProvider(api), seen, fetchMock };
}

describe('createHttpSearchProvider (plan D16)', () => {
  it('asks GET /api/v1/search grouped by kind with q, kinds and limit', async () => {
    const { provider, seen } = setup(() => Response.json({ groups: [] }));
    await provider.search('pricing', { limit: 5, kinds: ['task', 'meeting'] });
    const url = new URL(seen[0]?.url ?? '');
    expect(seen[0]?.method).toBe('GET');
    expect(url.pathname).toBe('/api/v1/search');
    expect(url.searchParams.get('q')).toBe('pricing');
    expect(url.searchParams.get('kinds')).toBe('task,meeting');
    expect(url.searchParams.get('limit')).toBe('5');
    expect(url.searchParams.get('group')).toBe('kind');
  });

  it('omits kinds when none are given', async () => {
    const { provider, seen } = setup(() => Response.json({ groups: [] }));
    await provider.search('x');
    expect(new URL(seen[0]?.url ?? '').searchParams.has('kinds')).toBe(false);
  });

  it('answers an empty kinds list without a request', async () => {
    const { provider, fetchMock } = setup(() => Response.json({ groups: [] }));
    expect(await provider.search('x', { kinds: [] })).toEqual({ groups: [] });
    expect(fetchMock).not.toHaveBeenCalled();
  });

  it('maps groups and items, dropping null-kind groups and extra fields', async () => {
    const { provider } = setup(() =>
      Response.json({
        groups: [
          {
            kind: 'task',
            total_estimate: 7,
            next_cursor: null,
            items: [
              hit('T-1'),
              hit('M-4', {
                kind: 'meeting',
                subtitle: 'Weekly',
                snippet: null,
                anchor: 'M-4@00:01:00',
                highlights: {},
                chip: { status: null },
              }),
            ],
          },
          { kind: null, total_estimate: 1, next_cursor: null, items: [hit('T-2')] },
        ],
        next_cursor: null,
        truncated: false,
      }),
    );
    const r = await provider.search('pricing');
    expect(r).toEqual({
      groups: [
        {
          kind: 'task',
          total_estimate: 7,
          items: [
            {
              ref: 'T-1',
              kind: 'task',
              title: 'Pricing page',
              snippet: 'about pricing',
              highlights: { title: [[0, 7]], snippet: [[6, 13]] },
              chip: { status: 'in_progress' },
            },
            {
              ref: 'M-4',
              kind: 'meeting',
              title: 'Pricing page',
              subtitle: 'Weekly',
              anchor: 'M-4@00:01:00',
              highlights: { title: [], snippet: [] },
              chip: { status: null },
            },
          ],
        },
      ],
    });
  });

  it('passes the abort signal; an abort propagates as an abort', async () => {
    const controller = new AbortController();
    const { provider, seen } = setup(
      (request) =>
        new Promise<Response>((_resolve, reject) => {
          request.signal.addEventListener('abort', () => {
            reject(new DOMException('aborted', 'AbortError'));
          });
        }),
    );
    const pending = provider.search('x', { signal: controller.signal });
    await vi.waitFor(() => {
      expect(seen).toHaveLength(1);
    });
    controller.abort();
    await expect(pending).rejects.toMatchObject({ name: 'AbortError' });
  });

  it('throws an ApiError for a non-OK answer', async () => {
    const { provider } = setup(() => new Response('{}', { status: 500 }));
    await expect(provider.search('x')).rejects.toBeInstanceOf(ApiError);
  });

  it('sends project only when asked, and keeps the project of a hit', async () => {
    const { provider, seen } = setup(() =>
      Response.json({
        groups: [
          {
            kind: 'task',
            total_estimate: 1,
            items: [hit('T-318', { project_id: '019a0000-0000-7000-8000-000000000002' })],
          },
        ],
      }),
    );
    await provider.search('pricing');
    expect(new URL(seen[0]?.url ?? '').searchParams.has('project')).toBe(false);
    const all = await provider.search('pricing', { project: 'all' });
    expect(new URL(seen[1]?.url ?? '').searchParams.get('project')).toBe('all');
    expect(all.groups[0]?.items[0]?.project_id).toBe('019a0000-0000-7000-8000-000000000002');
    await provider.search('pricing', { project: 'halcyon' });
    expect(new URL(seen[2]?.url ?? '').searchParams.get('project')).toBe('halcyon');
  });
});
