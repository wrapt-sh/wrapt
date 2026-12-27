import { screen } from '@testing-library/react';
import { act } from 'react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { runAxe } from '@/test/axe';
import { keepProgress, readProgress } from '../entry/progress';
import { blankPlan } from '../plan/plan';
import { instanceView, renderSetup, type FakeRoutes } from '../test-support';

const runner = (kind: string, name: string) => ({
  id: 'p1',
  kind,
  name,
  default: true,
  enabled: true,
});

async function show(preset: string, routes: FakeRoutes = {}) {
  keepProgress({
    plan: blankPlan(),
    screen: 'done',
    phase: 'finished',
    projectName: null,
    pasted: [],
  });
  const view = await renderSetup({
    pending: false,
    routes: {
      'GET /api/v1/admin/instance': {
        data: instanceView({ preset, public_origin: 'https://wrapt.example' }),
      },
      ...routes,
    },
  });
  await screen.findByRole('heading', { level: 1, name: 'Wrapt is ready' });
  return view;
}
const fact = async (label: string) =>
  (await screen.findByText(label)).closest<HTMLElement>('.ob3-fact');

afterEach(() => {
  window.sessionStorage.clear();
  vi.useRealTimers();
});

/** The server still looks, until `doneAfter` milliseconds of the faked clock have passed. */
function looking(doneAfter: number) {
  const start = Date.now();
  let reads = 0;
  const routes: FakeRoutes = {
    'GET /api/v1/admin/instance/environment': {
      data: { tools: {}, runners: [runner('host', 'managed-local')] },
    },
    'GET /api/v1/threads/options': () => {
      reads += 1;
      const done = Date.now() - start >= doneAfter;
      const host = done
        ? { unavailable: null, check: 'done', default_model: 'ollama/qwen4:latest' }
        : { unavailable: { code: 'not_connected' }, check: 'running', default_model: '' };
      return { data: { agents: [{ agent: 'opencode', host }] } };
    },
  };
  return { routes, reads: () => reads };
}
const pass = (ms: number) => act(() => vi.advanceTimersByTimeAsync(ms));
const FAKE = ['setTimeout', 'clearTimeout', 'setInterval', 'clearInterval', 'Date'] as const;

describe('Done', () => {
  it('on this computer: where agents work, with nothing about people', async () => {
    const { container } = await show('local', {
      'GET /api/v1/admin/instance/environment': {
        data: { tools: {}, runners: [runner('host', 'managed-local')] },
      },
    });
    expect(await fact('Wrapt runs on')).toHaveTextContent(/This (Mac|computer)/);
    expect(await fact('Agents work')).toHaveTextContent(/In folders on this/);
    expect(await fact('Project')).toHaveTextContent('Main');
    expect(screen.queryByText('People')).toBeNull();
    expect(await runAxe(container)).toEqual([]);
  });

  it('for a team: its address, and what is still missing with the page that adds it', async () => {
    await show('company', {
      'GET /api/v1/admin/invites': {
        data: {
          items: [
            { email: 'lena.brandt@wrapt.example', state: 'pending' },
            { email: 'omar.said@wrapt.example', state: 'pending' },
          ],
          next_cursor: null,
        },
      },
    });
    expect(await fact('Wrapt runs on')).toHaveTextContent('wrapt.example');
    expect(await fact('Agents work')).toHaveTextContent('Not yet · Admin › Runners');
    expect(await fact('AI accounts')).toHaveTextContent('Not yet · Admin › AI accounts');
    expect(await fact('People')).toHaveTextContent('2 invited');
    const link = screen.getByRole('link', { name: 'Admin › Runners' });
    expect(link).toHaveAttribute('href', '/admin/runners');
    link.click();
    expect(readProgress()).toBeNull();
  });

  it('names the models on this computer, which need no account, once the server has looked', async () => {
    let reads = 0;
    const opencode = (host: object) => ({
      data: { agents: [{ agent: 'opencode', unavailable: { code: 'not_connected' }, host }] },
    });
    await show('local', {
      'GET /api/v1/admin/instance/environment': {
        data: { tools: {}, runners: [runner('host', 'managed-local')] },
      },
      'GET /api/v1/threads/options': ({ query }) => {
        expect(query).toEqual({ check: 'opencode' });
        reads += 1;
        return reads === 1
          ? opencode({
              unavailable: { code: 'not_connected' },
              check: 'running',
              default_model: '',
            })
          : opencode({ unavailable: null, check: 'done', default_model: 'ollama/qwen4:latest' });
      },
    });
    expect(await fact('AI accounts')).toHaveTextContent('Looking for local models');
    expect(screen.queryByText('Not yet')).toBeNull();
    expect(
      await screen.findByText('OpenCode with local models', {}, { timeout: 5000 }),
    ).toBeVisible();
    expect(reads).toBe(2);
  });

  it('reads on as long as the server may look: a 40-second listing still ends on the local models', async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true, toFake: [...FAKE] });
    const server = looking(40_000);
    await show('local', server.routes);
    expect(await fact('AI accounts')).toHaveTextContent('Looking for local models');
    await pass(50_000);
    expect(await fact('AI accounts')).toHaveTextContent('OpenCode with local models');
  });

  it('a check that never ends: after the server would call it lost, Done stops and says Not yet', async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true, toFake: [...FAKE] });
    const server = looking(Number.POSITIVE_INFINITY);
    await show('local', server.routes);
    await pass(60_000);
    expect(await fact('AI accounts')).toHaveTextContent('Looking for local models');
    await pass(25_000);
    expect(await fact('AI accounts')).toHaveTextContent('Not yet · Admin › AI accounts');
    const reads = server.reads();
    expect(reads).toBeLessThanOrEqual(30);
    await pass(30_000);
    expect(server.reads()).toBe(reads);
  });

  it('leaves out what could not be read', async () => {
    await show('personal', { 'GET /api/v1/threads/pool/buckets': { status: 500 } });
    expect(await fact('Wrapt runs on')).toBeVisible();
    expect(screen.queryByText('AI accounts')).toBeNull();
  });
});
