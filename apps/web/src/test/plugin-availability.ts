import { vi } from 'vitest';
import { createStubApi, type PlatformApi, type RequestOptions } from '@/data/api';
import type { PluginState } from '@/shell/plugins/queries';

/** One iframe panel of an availability row. */
export interface TestPanel {
  id: string;
  title: string;
  url: string;
}

/** What the mocked `GET /api/v1/plugins/availability` answers next. */
export type Answer =
  | { kind: 'ok'; items: { id: string; state: PluginState; panels?: TestPanel[] }[] }
  | { kind: 'status'; status: number }
  | { kind: 'network' };

export const ok = (items: Record<string, PluginState>): Answer => ({
  kind: 'ok',
  items: Object.entries(items).map(([id, state]) => ({ id, state })),
});

/** Like `ok`, with the iframe panels of the plugins named in `panels` (PL8-2). */
export const okPanels = (
  items: Record<string, PluginState>,
  panels: Record<string, TestPanel[]>,
): Answer => ({
  kind: 'ok',
  items: Object.entries(items).map(([id, state]) => {
    const own = panels[id];
    return own === undefined ? { id, state } : { id, state, panels: own };
  }),
});

/**
 * A stub API whose `request` answers from `answer.current`, so a test changes the answer between
 * reads (a plugin switched off and on, a 403, a network failure).
 */
export function pluginAvailabilityApi(answer: { current: Answer }): {
  request: ReturnType<typeof vi.fn>;
  api: PlatformApi;
} {
  // eslint-disable-next-line @typescript-eslint/no-unused-vars
  const request = vi.fn((_method: string, _path: string, _options?: RequestOptions) => {
    const now = answer.current;
    if (now.kind === 'network') return Promise.reject(new Error('offline'));
    if (now.kind === 'status') {
      return Promise.resolve({
        error: { type: 'about:blank', title: 'Refused', status: now.status, code: 'forbidden' },
        response: new Response(null, { status: now.status }),
      });
    }
    return Promise.resolve({
      data: { items: now.items },
      response: new Response(null, { status: 200 }),
    });
  });
  return { request, api: createStubApi({ request: request as never }) };
}
