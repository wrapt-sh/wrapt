import { act, configure, fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { http, HttpResponse } from 'msw';
import { setupServer } from 'msw/node';
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest';
import { setDataLayer } from '@/data/current';
import {
  AUDIT_IDS,
  auditDetailFixture,
  initialAuditEntries,
  initialSystemState,
} from '@/mocks/admin-fixtures';
import { MOCK_USERS } from '@/mocks/fixtures';
import { handlers } from '@/mocks/handlers';
import { endMockSession, mockState, resetMockState } from '@/mocks/state';
import { seedDemoTasks } from '@/mocks/tasks-demo';
import { renderShell, signInMock, type MockSignedIn } from '@/shell/states/test-harness';
import { QueryClientProvider } from '@tanstack/react-query';
import { createMemoryHistory, RouterProvider } from '@tanstack/react-router';
import { createAppQueryClient } from '@/data/query-client';
import { createDataLayer } from '@/data/layer';
import { createAppRouter } from '@/router';
import { createShellServices } from '@/shell/services';
import { createTestRouteTree } from '@/test/route-tree';
import type { Paths } from '@wrapt/api-client/client';
import { unwrap } from '@wrapt/api-client/query';
import { mockBootstrap } from '@/shell/mocks/user';
import { parseRef } from '@/shell/sdk';

const download = vi.hoisted(() => vi.fn());
vi.mock('@/shell/download', () => ({ downloadBlob: download }));
const server = setupServer(...handlers);
const initialZone = mockBootstrap.preferences.time_zone ?? null;
let signed: MockSignedIn;
const requests: URL[] = [];
beforeAll(() => {
  server.listen({ onUnhandledFrame: 'error' });
});
afterAll(() => {
  server.close();
});
beforeEach(() => {
  sessionStorage.clear();
  resetMockState();
  signed = signInMock(0);
  requests.length = 0;
  download.mockReset();
  server.events.on('request:start', ({ request }) => {
    const url = new URL(request.url);
    if (url.pathname === '/api/v1/admin/audit') requests.push(url);
  });
});
afterEach(() => {
  mockBootstrap.preferences.time_zone = initialZone;
  server.resetHandlers();
  server.events.removeAllListeners();
  endMockSession();
  setDataLayer(undefined);
  vi.restoreAllMocks();
});

const mount = (query = '') =>
  renderShell(`/admin/audit${query}`, { role: 'admin', api: signed.api });
async function mountMockBuild(query = '') {
  seedDemoTasks();
  const services = createShellServices(await signed.api.getBootstrap(), { api: signed.api });
  expect(services.registry.modules.some((module) => module.id === 'tasks')).toBe(true);
  const queryClient = createAppQueryClient();
  setDataLayer(
    createDataLayer(queryClient, {
      registry: services.registry,
      viewer: () => ({ role: services.user.role, features: services.features }),
    }),
  );
  const router = createAppRouter({
    queryClient,
    shell: services,
    history: createMemoryHistory({ initialEntries: [`/admin/audit${query}`] }),
    routeTree: createTestRouteTree(services.registry.modules),
  });
  await router.load();
  const view = render(
    <QueryClientProvider client={queryClient}>
      <RouterProvider router={router} />
    </QueryClientProvider>,
  );
  return { ...view, router, services };
}
const lastQuery = () => requests.at(-1)?.searchParams;
async function choose(label: string, option: string) {
  const user = userEvent.setup();
  await user.click(await screen.findByRole('combobox', { name: label }));
  await user.click(await screen.findByRole('option', { name: option }));
}
async function exportAs(format: 'CSV' | 'JSON lines') {
  const user = userEvent.setup();
  await user.click(screen.getByRole('button', { name: 'Export' }));
  await user.click(await screen.findByRole('menuitem', { name: format }));
}

// Each drawer and table waits for the mock list and detail requests; a busy CI runner needs more
// than Testing Library's 1 s default (CI, 2026-10-25). Test files are isolated, so this stays here.
configure({ asyncUtilTimeout: 5000 });

describe('Admin › Audit', { timeout: 20_000 }, () => {
  it('renders people and agents by name, subject chips and the mockup table columns', async () => {
    await mountMockBuild();
    const table = await screen.findByRole('table', { name: 'Audit entries' });
    for (const name of ['Time', 'Actor', 'Action', 'Subject', 'Outcome', 'Category'])
      expect(within(table).getByRole('columnheader', { name })).toBeVisible();
    expect(await within(table).findByText('Agent for Maya Lind')).toBeVisible();
    expect(await within(table).findByText('Tom Becker')).toBeVisible();
    expect(
      within(table).getAllByRole('link', { name: 'T-311 Make task imports resumable' }).length,
    ).toBeGreaterThan(0);
    expect(table).not.toHaveTextContent(MOCK_USERS[0]?.user.id ?? 'raw id');
  });

  it('renders every fixture subject title through the mock-build module registry and HTTP resolver', async () => {
    const { services } = await mountMockBuild();
    // Include nested chain, event, job and workflow data, rather than a hand-picked ref list.
    const refsIn = (value: unknown): string[] => {
      if (typeof value === 'string')
        return value.startsWith('user:') || parseRef(value).ok ? [value] : [];
      if (Array.isArray(value)) return value.flatMap(refsIn);
      if (value && typeof value === 'object') return Object.values(value).flatMap(refsIn);
      return [];
    };
    const refs = [
      ...new Set(
        refsIn([
          initialAuditEntries(),
          ...Object.values(AUDIT_IDS).map((id) => auditDetailFixture(id)),
          initialSystemState(),
        ]),
      ),
    ];
    type Refs =
      Paths['/api/v1/refs:resolve']['get']['responses'][200]['content']['application/json'];
    const batch = unwrap(
      await signed.api.request<Refs>('GET', '/api/v1/refs:resolve', {
        query: { refs: refs.filter((ref) => !ref.startsWith('user:')).join(',') },
      }),
    );
    const table = await screen.findByRole('table', { name: 'Audit entries' });
    for (const item of batch.items) {
      expect(item.state, item.ref).toBe('active');
      expect(item.title).toBeTruthy();
      expect(item.title).not.toBe(item.ref);
      const resolved = await services.refs.resolve(item.ref);
      expect(resolved.title).toBe(item.title);
      const chips = await within(table).findAllByRole('link', {
        name: `${item.ref} ${item.title ?? ''}`,
      });
      expect(chips.length).toBeGreaterThan(0);
    }
    for (const ref of refs.filter((ref) => ref.startsWith('user:'))) {
      const person = MOCK_USERS.find(({ user }) => user.id === ref.slice(5));
      expect(person, ref).toBeDefined();
      expect(await within(table).findByText(person?.user.display_name ?? '')).toBeVisible();
      expect(table).not.toHaveTextContent(ref);
    }
    expect(table).toHaveTextContent('Make task imports resumable');
    expect(table).toHaveTextContent('Kestrel Robotics');
    expect(table).not.toHaveTextContent('Not found');
  });

  it('reads every audit filter from the URL into the wire query and keeps System search params', async () => {
    const actor = MOCK_USERS[0]?.user.id ?? '';
    const { router } = await mount(
      `?category=security,agent_call&actor=${actor}&actor_type=agent&agent=TH-18&subject=T-311&action=tasks.*&outcome=success&from=2026-10-01T00:00:00Z&to=2026-11-01T00:00:00Z&tab=jobs&setting=system.maintenance&job=example&workflow=example&dl_consumer=activity&dl_state=open&job_queue=default&job_state=retryable&job_kind=search.backfill`,
    );
    await waitFor(() => {
      expect(lastQuery()?.get('actor_user_id')).toBe(actor);
    });
    expect(Object.fromEntries(lastQuery() ?? [])).toMatchObject({
      category: 'security,agent_call',
      actor_type: 'agent',
      agent_ref: 'TH-18',
      subject_ref: 'T-311',
      action: 'tasks.*',
      outcome: 'success',
      from: '2026-10-01T00:00:00Z',
      to: '2026-11-01T00:00:00Z',
    });
    expect(router.state.location.search).toMatchObject({
      tab: 'jobs',
      setting: 'system.maintenance',
      job: 'example',
      workflow: 'example',
      dl_consumer: 'activity',
      dl_state: 'open',
      job_queue: 'default',
      job_state: 'retryable',
      job_kind: 'search.backfill',
    });
    expect(lastQuery()?.has('entry')).toBe(false);
    expect(lastQuery()?.has('tab')).toBe(false);
  });

  it('writes category chips, selects, text inputs and the actor picker to URL and request', async () => {
    const user = userEvent.setup();
    const { router } = await mount();
    await user.click(await screen.findByRole('button', { name: 'Security' }));
    await waitFor(() => {
      expect(lastQuery()?.get('category')).toBe('security');
    });
    expect(router.state.location.search).toMatchObject({ category: ['security'] });
    await choose('Actor type', 'Agent');
    await choose('Outcome', 'Denied');
    for (const [label, key, value] of [
      ['Agent reference', 'agent_ref', 'TH-18'],
      ['Subject', 'subject_ref', 'T-311'],
      ['Action', 'action', 'tasks.*'],
    ] as const) {
      fireEvent.change(screen.getByLabelText(label), { target: { value } });
      await waitFor(() => {
        expect(lastQuery()?.get(key)).toBe(value);
      });
    }
    await user.click(screen.getByRole('combobox', { name: 'Actor' }));
    await user.click(await screen.findByRole('option', { name: /Tom Becker/ }));
    await waitFor(() => {
      expect(lastQuery()?.get('actor_user_id')).toBe(MOCK_USERS[1]?.user.id);
    });
    expect(lastQuery()?.get('actor_type')).toBe('agent');
    expect(lastQuery()?.get('outcome')).toBe('denied');
    expect(router.state.location.search).toMatchObject({
      actor_type: 'agent',
      outcome: 'denied',
      agent: 'TH-18',
      subject: 'T-311',
      action: 'tasks.*',
    });
    expect(await screen.findByText('tasks.created', { selector: 'option' })).toBeInTheDocument();
  });

  it.each([
    ['Last hour', '1h', 3_600_000],
    ['24 hours', '24h', 86_400_000],
    ['7 days', '7d', 604_800_000],
    ['30 days', '30d', 2_592_000_000],
  ] as const)(
    'resolves %s once and writes its preset to the URL',
    async (label, range, duration) => {
      const now = Date.parse('2026-10-25T12:00:00Z');
      vi.spyOn(Date, 'now').mockReturnValue(now);
      const { router } = await mount();
      await choose('Time range', label);
      await waitFor(() => {
        expect(lastQuery()?.get('from')).toBe(new Date(now - duration).toISOString());
      });
      expect(lastQuery()?.get('to')).toBe(new Date(now).toISOString());
      expect(router.state.location.search).toMatchObject({ range });
      expect(screen.getByText(/Showing/)).toHaveTextContent(label);
      await choose('Time range', 'Any time');
      await waitFor(() => {
        expect(lastQuery()?.has('from')).toBe(false);
      });
    },
  );

  it('keeps relative bounds after the clock advances on Load more, and Refresh resolves new bounds (M2)', async () => {
    let now = Date.parse('2026-10-25T12:00:00Z');
    vi.spyOn(Date, 'now').mockImplementation(() => now);
    let initial = '';
    server.use(
      http.get('/api/v1/admin/audit', ({ request }) => {
        const q = new URL(request.url).searchParams;
        const bounds = `${q.get('from') ?? ''}/${q.get('to') ?? ''}`;
        if (!q.has('cursor')) {
          initial = bounds;
          return HttpResponse.json({
            items: initialAuditEntries(now).slice(0, 1),
            next_cursor: 'bound-cursor',
          });
        }
        if (bounds !== initial)
          return HttpResponse.json({ code: 'cursor_mismatch' }, { status: 400 });
        return HttpResponse.json({
          items: initialAuditEntries(now).slice(1, 2),
          next_cursor: null,
        });
      }),
    );
    const user = userEvent.setup();
    const { router } = await mount('?range=1h');
    await screen.findByRole('button', { name: 'Load more' });
    const first = Object.fromEntries(lastQuery() ?? []);
    now += 600_000;
    // Opening/closing a drawer is not a new filter traversal.
    await act(async () => {
      await router.navigate({
        to: '.',
        search: (old: Record<string, unknown>) => ({ ...old, entry: AUDIT_IDS.updated }),
      } as never);
    });
    await screen.findByRole('dialog');
    await user.keyboard('{Escape}');
    await waitFor(() => {
      expect(screen.queryByRole('dialog')).toBeNull();
    });
    await user.click(screen.getByRole('button', { name: 'Load more' }));
    await waitFor(() => {
      expect(lastQuery()?.get('cursor')).toBe('bound-cursor');
    });
    expect(lastQuery()?.get('from')).toBe(first['from']);
    expect(lastQuery()?.get('to')).toBe(first['to']);
    expect(await screen.findByText('tasks.created', { selector: 'button' })).toBeVisible();
    await user.click(screen.getByRole('button', { name: 'Refresh' }));
    await waitFor(() => {
      expect(lastQuery()?.get('to')).toBe(new Date(now).toISOString());
    });
    expect(lastQuery()?.has('cursor')).toBe(false);
    expect(screen.getByText(/Showing/)).toHaveTextContent('12:10');
  });

  it('keeps Custom selected after a preset and filters with both datetime bounds (m1)', async () => {
    mockBootstrap.preferences.time_zone = 'UTC';
    const { router } = await mount();
    await choose('Time range', '24 hours');
    await waitFor(() => {
      expect(router.state.location.search).toMatchObject({ range: '24h' });
    });
    await choose('Time range', 'Custom');
    await waitFor(() =>
      expect(screen.getByRole('combobox', { name: 'Time range' })).toHaveTextContent('Custom'),
    );
    expect(router.state.location.search).toMatchObject({ range: 'custom' });
    expect(screen.getByLabelText('From')).toBeVisible();
    expect(screen.getByLabelText('To')).toBeVisible();
    fireEvent.change(screen.getByLabelText('From'), { target: { value: '2026-10-25T09:30' } });
    await waitFor(() => {
      expect(lastQuery()?.get('from')).toBe('2026-10-25T09:30:00.000Z');
    });
    fireEvent.change(screen.getByLabelText('To'), { target: { value: '2026-10-25T10:30' } });
    await waitFor(() => {
      expect(lastQuery()?.get('to')).toBe('2026-10-25T10:30:00.000Z');
    });
    expect(lastQuery()?.get('from')).toBe('2026-10-25T09:30:00.000Z');
    expect(router.state.location.search).toMatchObject({
      from: '2026-10-25T09:30:00.000Z',
      to: '2026-10-25T10:30:00.000Z',
    });
    expect(screen.getByLabelText('From')).toBeVisible();
    expect(screen.getByLabelText('To')).toBeVisible();
    expect(screen.getByRole('combobox', { name: 'Time range' })).toHaveTextContent('Custom');
  });

  it('converts custom datetime-local fields in the viewer zone, not the machine zone', async () => {
    mockBootstrap.preferences.time_zone = 'Asia/Kathmandu';
    const view = await mount();
    await choose('Time range', 'Custom');
    fireEvent.change(screen.getByLabelText('From'), { target: { value: '2026-10-25T09:30' } });
    await waitFor(() => {
      expect(lastQuery()?.get('from')).toBe('2026-10-25T03:45:00.000Z');
    });
    fireEvent.change(screen.getByLabelText('To'), { target: { value: '2026-10-25T10:30' } });
    await waitFor(() => {
      expect(lastQuery()?.get('to')).toBe('2026-10-25T04:45:00.000Z');
    });
    expect(lastQuery()?.get('from')).toBe('2026-10-25T03:45:00.000Z');
    expect(view.router.state.location.search).toMatchObject({
      from: '2026-10-25T03:45:00.000Z',
      to: '2026-10-25T04:45:00.000Z',
    });
    expect(screen.getByLabelText('From')).toHaveValue('2026-10-25T09:30');
  });

  it('rejects reversed custom bounds locally', async () => {
    await mount();
    await choose('Time range', 'Custom');
    fireEvent.change(screen.getByLabelText('From'), { target: { value: '2026-10-26T12:00' } });
    fireEvent.change(screen.getByLabelText('To'), { target: { value: '2026-10-25T12:00' } });
    expect(await screen.findByText('From must be before To.')).toBeVisible();
    expect(screen.getByRole('button', { name: 'Export' })).toBeDisabled();
  });

  it('restores custom fields on Back and hides them when the URL changes to a preset', async () => {
    mockBootstrap.preferences.time_zone = 'UTC';
    const { router } = await mount('?from=2026-10-25T12:00:00Z&to=2026-10-25T13:00:00Z');
    fireEvent.change(await screen.findByLabelText('From'), {
      target: { value: '2026-10-25T12:30' },
    });
    await waitFor(() => {
      expect(lastQuery()?.get('from')).toBe('2026-10-25T12:30:00.000Z');
    });
    act(() => {
      router.history.back();
    });
    await waitFor(() => {
      expect(screen.getByLabelText('From')).toHaveValue('2026-10-25T12:00');
    });
    await act(async () => {
      await router.navigate({ to: '.', search: { range: '1h' } } as never);
    });
    expect(screen.queryByLabelText('From')).toBeNull();
  });

  it('Refresh restarts an Any time traversal at the first page', async () => {
    server.use(
      http.get('/api/v1/admin/audit', ({ request }) => {
        const cursor = new URL(request.url).searchParams.get('cursor');
        return HttpResponse.json({
          items: initialAuditEntries().slice(cursor ? 1 : 0, cursor ? 2 : 1),
          next_cursor: cursor ? null : 'next',
        });
      }),
    );
    const user = userEvent.setup();
    await mount();
    await user.click(await screen.findByRole('button', { name: 'Load more' }));
    await waitFor(() => {
      expect(lastQuery()?.get('cursor')).toBe('next');
    });
    await screen.findByRole('button', { name: 'tasks.created' });
    await user.click(screen.getByRole('button', { name: 'Refresh' }));
    await waitFor(() => {
      expect(requests).toHaveLength(3);
    });
    expect(lastQuery()?.has('cursor')).toBe(false);
    expect(screen.queryByRole('button', { name: 'tasks.created' })).toBeNull();
  });

  it('opens a deep-linked drawer with facts, JSON, chain navigation and the same-request list', async () => {
    const { router } = await mountMockBuild(`?entry=${AUDIT_IDS.updated}`);
    const dialog = await screen.findByRole('dialog');
    expect(await within(dialog).findByText('Wrapt example browser')).toBeVisible();
    expect(within(dialog).getByText('192.0.2.24')).toBeVisible();
    expect(within(dialog).getByRole('heading', { name: 'Details' })).toBeVisible();
    expect(within(dialog).getByText(/changed_fields/)).toBeVisible();
    expect(within(dialog).getByText(/"done"/)).toBeVisible();
    expect(within(dialog).getByRole('heading', { name: 'Same request' })).toBeVisible();
    const chain = within(dialog).getByRole('region', { name: 'Causation chain' });
    expect(
      await within(chain).findByRole('link', { name: 'T-311 Make task imports resumable' }),
    ).toBeVisible();
    expect(dialog).not.toHaveTextContent('Not found');
    await userEvent.click(within(chain).getByRole('button', { name: /tasks.created/ }));
    await waitFor(() => {
      expect(router.state.location.search).toMatchObject({ entry: AUDIT_IDS.created });
    });
    expect(await within(dialog).findByRole('heading', { name: 'tasks.created' })).toBeVisible();
    const related = within(dialog).getByRole('region', { name: 'Same request' });
    await userEvent.click(within(related).getByRole('button', { name: /tasks.updated/ }));
    await waitFor(() => {
      expect(router.state.location.search).toMatchObject({ entry: AUDIT_IDS.updated });
    });
  });

  it.each([
    ['hidden', 'Event payload is hidden. You do not have access to this content.'],
    ['expired', 'This event has expired from the event store.'],
    ['security', 'This entry has no event.'],
  ] as const)('shows the %s event note', async (key, note) => {
    await mount(`?entry=${AUDIT_IDS[key]}`);
    expect(await within(await screen.findByRole('dialog')).findByText(note)).toBeVisible();
  });

  it('copies technical ids in the drawer', async () => {
    const user = userEvent.setup();
    const clipboard = vi.spyOn(navigator.clipboard, 'writeText').mockResolvedValue();
    await mount(`?entry=${AUDIT_IDS.updated}`);
    const dialog = await screen.findByRole('dialog');
    await user.click(await within(dialog).findByRole('button', { name: 'Copy request id' }));
    expect(clipboard).toHaveBeenCalledWith(auditDetailFixture(AUDIT_IDS.updated)?.entry.request_id);
  });

  it('focuses rows, opens on Enter and closes on Escape without losing filters', async () => {
    const user = userEvent.setup();
    const { router } = await mount('?action=tasks.*');
    const row = await screen.findByRole('row', { name: /tasks.updated/ });
    expect(row).toHaveAttribute('tabindex', '0');
    row.focus();
    await user.keyboard('{Enter}');
    await screen.findByRole('dialog');
    expect(router.state.location.search).toMatchObject({
      entry: AUDIT_IDS.updated,
      action: 'tasks.*',
    });
    await user.keyboard('{Escape}');
    await waitFor(() => {
      expect(screen.queryByRole('dialog')).toBeNull();
    });
    expect(router.state.location.search).toMatchObject({ action: 'tasks.*' });
    expect(router.state.location.search).not.toHaveProperty('entry', AUDIT_IDS.updated);
  });

  it.each([
    ['CSV', 'csv', 'text/csv; charset=utf-8', 'occurred_at,action\r\n2026-10-25,tasks.updated\r\n'],
    ['JSON lines', 'jsonl', 'application/x-ndjson', '{"action":"tasks.updated"}\n'],
  ] as const)(
    'exports %s as a blob with current filters and the server filename',
    async (label, format, contentType, content) => {
      let body: unknown;
      let csrf: string | null = null;
      server.use(
        http.post('/api/v1/admin/audit\\:export', async ({ request }) => {
          body = await request.json();
          csrf = request.headers.get('X-CSRF-Token');
          return new HttpResponse(content, {
            headers: {
              'Content-Type': contentType,
              'Content-Disposition': `attachment; filename="server-chosen.${format}"`,
            },
          });
        }),
      );
      await mount('?category=security&action=settings.value.*&range=1h');
      await screen.findByRole('button', { name: 'Export' });
      await exportAs(label);
      await waitFor(() => {
        expect(download).toHaveBeenCalledOnce();
      });
      expect(body).toMatchObject({
        format,
        category: ['security'],
        action: 'settings.value.*',
      });
      expect(body).toHaveProperty('from', expect.any(String));
      expect(body).toHaveProperty('to', expect.any(String));
      expect(body).not.toHaveProperty('range');
      expect(body).not.toHaveProperty('cursor');
      expect(csrf).toBe(signed.csrf);
      const [blob, filename] = download.mock.calls[0] as [Blob, string];
      expect(blob).toBeInstanceOf(Blob);
      expect(await blob.text()).toBe(content);
      expect(filename).toBe(`server-chosen.${format}`);
    },
  );

  it('shows the step-up prompt with a return link and does not download', async () => {
    mockState.stepUpRequired = true;
    await mount('?category=security');
    await exportAs('CSV');
    expect(await screen.findByText("Confirm it's you")).toBeVisible();
    expect(screen.getByRole('link', { name: 'Sign in again' }).getAttribute('href')).toContain(
      'return=',
    );
    expect(download).not.toHaveBeenCalled();
  });

  it('explains too_many_rows without downloading a partial file', async () => {
    server.use(
      http.post('/api/v1/admin/audit\\:export', () =>
        HttpResponse.json(
          {
            type: 'https://wrapt.example/problems/validation_failed',
            title: 'Too many rows',
            status: 422,
            code: 'validation_failed',
            errors: [{ field: 'filters', code: 'too_many_rows', limit: 10000 }],
          },
          { status: 422 },
        ),
      ),
    );
    await mount();
    await exportAs('JSON lines');
    expect(
      await screen.findByText('More than 10,000 entries match. Narrow the filters.'),
    ).toBeVisible();
    expect(download).not.toHaveBeenCalled();
  });

  it('shows empty and retryable error states', async () => {
    server.use(
      http.get('/api/v1/admin/audit', () => HttpResponse.json({ items: [], next_cursor: null })),
    );
    const view = await mount();
    expect(await screen.findByText('No audit entries match these filters')).toBeVisible();
    view.unmount();
    server.use(http.get('/api/v1/admin/audit', () => new HttpResponse(null, { status: 500 })));
    await mount();
    expect(await screen.findByText("Couldn't load audit entries")).toBeVisible();
    expect(screen.getByRole('button', { name: 'Retry' })).toBeVisible();
  });

  it('shows no-access to members without requesting audit data', async () => {
    await renderShell('/admin/audit', { role: 'member', api: signed.api });
    expect(await screen.findByRole('heading', { name: 'Admin is for admins' })).toBeVisible();
    expect(requests).toHaveLength(0);
  });
});
