import { act, fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { onlineManager, QueryClientProvider } from '@tanstack/react-query';
import { createMemoryHistory, RouterProvider } from '@tanstack/react-router';
import { http, HttpResponse } from 'msw';
import { setupServer } from 'msw/node';
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it } from 'vitest';
import { takeNotifications } from '@/data/notify';
import { setDataLayer } from '@/data/current';
import { createDataLayer } from '@/data/layer';
import { createAppQueryClient } from '@/data/query-client';
import { SYSTEM_IDS } from '@/mocks/admin-fixtures';
import { handlers } from '@/mocks/handlers';
import { MOCK_USERS } from '@/mocks/fixtures';
import { endMockSession, mockState, resetMockState } from '@/mocks/state';
import { seedDemoTasks } from '@/mocks/tasks-demo';
import { createAppRouter } from '@/router';
import { createShellServices } from '@/shell/services';
import { renderShell, signInMock, type MockSignedIn } from '@/shell/states/test-harness';
import { maintenanceStore } from '@/shell/system/maintenance-store';
import { createTestRouteTree } from '@/test/route-tree';

const server = setupServer(...handlers);
const jobId = '019a1960-0000-7000-8000-000000000201';
const workflowId = '019a1960-0000-7000-8000-000000000301';
let signed: MockSignedIn;
const requests: Request[] = [];
beforeAll(() => {
  server.listen({ onUnhandledFrame: 'error' });
});
afterAll(() => {
  server.close();
});
beforeEach(() => {
  sessionStorage.clear();
  resetMockState();
  signed = signInMock();
  requests.length = 0;
  takeNotifications();
  maintenanceStore.getState().setMaintenance({ read_only: false });
  onlineManager.setOnline(true);
  server.events.on('request:start', ({ request }) => {
    if (new URL(request.url).pathname.startsWith('/api/v1/admin/')) requests.push(request.clone());
  });
});
afterEach(() => {
  server.resetHandlers();
  server.events.removeAllListeners();
  endMockSession();
  setDataLayer(undefined);
  onlineManager.setOnline(true);
  maintenanceStore.getState().setMaintenance({ read_only: false });
});
const mount = (query = '') =>
  renderShell(`/admin/system${query}`, { role: 'admin', api: signed.api });
async function mountMockBuild(query: string) {
  seedDemoTasks();
  const services = createShellServices(await signed.api.getBootstrap(), { api: signed.api });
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
    history: createMemoryHistory({ initialEntries: [`/admin/system${query}`] }),
    routeTree: createTestRouteTree(services.registry.modules),
  });
  await router.load();
  render(
    <QueryClientProvider client={queryClient}>
      <RouterProvider router={router} />
    </QueryClientProvider>,
  );
  return services;
}
const writes = () => requests.filter((request) => request.method !== 'GET');
async function choose(label: string, option: string) {
  await userEvent.click(await screen.findByRole('combobox', { name: label }));
  await userEvent.click(await screen.findByRole('option', { name: option }));
}
async function openSetting(key: string) {
  await mount(`?setting=${key}`);
  const dialog = await screen.findByRole('dialog', { name: key });
  await within(dialog).findByRole('button', { name: 'Save' });
  return dialog;
}

describe('Admin › System', () => {
  it.each([
    ['settings', 'Runtime settings'],
    ['events', 'Event consumers'],
    ['jobs', 'Queues'],
    ['search', 'Search kinds'],
  ])('reads the %s tab from the URL', async (tab, table) => {
    await mount(`?tab=${tab}`);
    expect(await screen.findByRole('table', { name: table })).toBeVisible();
    expect(screen.getByRole('tab', { name: new RegExp(tab, 'i') })).toHaveAttribute(
      'aria-selected',
      'true',
    );
  });

  it('changes tabs through the URL and restores selection on Back', async () => {
    const { router } = await mount();
    await userEvent.click(await screen.findByRole('tab', { name: 'Events' }));
    await screen.findByRole('table', { name: 'Event consumers' });
    expect(router.state.location.search).toMatchObject({ tab: 'events' });
    act(() => {
      router.history.back();
    });
    expect(await screen.findByRole('table', { name: 'Runtime settings' })).toBeVisible();
  });

  it.each([
    ['events', 'Dead letters'],
    ['jobs', 'Workflows'],
  ])(
    'renders every %s subject title through the mock-build registry and HTTP resolver',
    async (tab, label) => {
      const services = await mountMockBuild(`?tab=${tab}`);
      const subjects =
        tab === 'events'
          ? mockState.system.deadLetters.map((letter) => letter.subject_ref)
          : mockState.system.workflows.map(({ run }) => run.subject_ref);
      const table = await screen.findByRole('table', { name: label });
      for (const ref of new Set(subjects)) {
        expect(ref).toBeTruthy();
        const subject = await services.refs.resolve(ref ?? '');
        expect(subject.state, ref ?? '').toBe('active');
        expect(subject.title).toBeTruthy();
        expect(subject.title).not.toBe(ref);
        const chips = await within(table).findAllByRole('link', {
          name: `${ref ?? ''} ${subject.title ?? ''}`,
        });
        expect(chips.length).toBe(subjects.filter((value) => value === ref).length);
      }
      expect(table).not.toHaveTextContent('Not found');
    },
  );

  it('renders the workflow drawer subject title with the demo board and HTTP resolver', async () => {
    await mountMockBuild(`?tab=jobs&workflow=${SYSTEM_IDS.workflow}`);
    const dialog = await screen.findByRole('dialog');
    expect(
      await within(dialog).findByRole('link', { name: 'T-311 Make task imports resumable' }),
    ).toBeVisible();
    expect(dialog).not.toHaveTextContent('Not found');
  });

  it('lists settings with named actors, opens a drawer and links to change history', async () => {
    const { router } = await mount();
    const table = await screen.findByRole('table', { name: 'Runtime settings' });
    expect(await within(table).findByText('Maya Lind')).toBeVisible();
    await userEvent.click(within(table).getByRole('button', { name: 'tasks.enabled' }));
    const dialog = await screen.findByRole('dialog');
    expect(await within(dialog).findByText('Enable the Tasks module.')).toBeVisible();
    for (const name of ['Default', 'Value', 'Effective'])
      expect(within(dialog).getByText(name, { exact: true })).toBeVisible();
    expect(router.state.location.search).toMatchObject({ setting: 'tasks.enabled' });
    expect(within(dialog).getByRole('link', { name: 'History' })).toHaveAttribute(
      'href',
      '/admin/audit?category=security&action=settings.value.*',
    );
  });

  it.each([
    ['tasks.enabled', 'boolean'],
    ['jobs.limit', 'number'],
    ['search.mode', 'enum'],
    ['system.labels', 'json'],
  ])('edits %s and sends If-Match, merge-patch and an idempotency key', async (key, kind) => {
    const dialog = await openSetting(key);
    if (kind === 'boolean')
      await userEvent.click(within(dialog).getByRole('switch', { name: 'Setting value' }));
    if (kind === 'number')
      fireEvent.change(within(dialog).getByLabelText('Setting value'), { target: { value: '8' } });
    if (kind === 'enum') await choose('Setting value', 'missing');
    if (kind === 'json')
      fireEvent.change(within(dialog).getByLabelText('Setting value'), {
        target: { value: '{"region":"west"}' },
      });
    await userEvent.click(within(dialog).getByRole('button', { name: 'Save' }));
    await waitFor(() => {
      expect(writes()).toHaveLength(1);
    });
    const request = writes()[0];
    expect(request?.headers.get('If-Match')).toBe('"1"');
    expect(request?.headers.get('Content-Type')).toBe('application/merge-patch+json');
    expect(request?.headers.get('Idempotency-Key')).toBeTruthy();
    expect(await request?.json()).toEqual({
      value:
        kind === 'boolean'
          ? false
          : kind === 'number'
            ? 8
            : kind === 'enum'
              ? 'missing'
              : { region: 'west' },
    });
    await waitFor(() => expect(within(dialog).getByRole('button', { name: 'Save' })).toBeEnabled());
  });

  it('edits gate targeting through people, groups, percentage and the all switch', async () => {
    const dialog = await openSetting('events.enabled');
    await userEvent.click(within(dialog).getByRole('switch', { name: 'Everyone' }));
    fireEvent.change(within(dialog).getByLabelText('Percentage'), { target: { value: '25' } });
    fireEvent.change(within(dialog).getByLabelText('Groups'), {
      target: { value: '019a1960-0000-7000-8000-000000000401' },
    });
    await userEvent.click(await within(dialog).findByRole('combobox', { name: 'Users' }));
    await userEvent.click(await screen.findByRole('option', { name: /Tom Becker/ }));
    await userEvent.keyboard('{Escape}');
    await userEvent.click(within(dialog).getByRole('button', { name: 'Save' }));
    await waitFor(() => {
      expect(writes()).toHaveLength(1);
    });
    expect(await writes()[0]?.json()).toEqual({
      value: {
        all: true,
        percentage: 25,
        users: [MOCK_USERS[1]?.user.id],
        groups: ['019a1960-0000-7000-8000-000000000401'],
      },
    });
  });

  it('rejects invalid JSON locally and resets with value null', async () => {
    const dialog = await openSetting('system.labels');
    fireEvent.change(within(dialog).getByLabelText('Setting value'), {
      target: { value: '{broken' },
    });
    await userEvent.click(within(dialog).getByRole('button', { name: 'Save' }));
    expect(await within(dialog).findByText('Enter valid JSON.')).toBeVisible();
    expect(writes()).toHaveLength(0);
    await userEvent.click(within(dialog).getByRole('button', { name: 'Reset to default' }));
    await waitFor(() => {
      expect(writes()).toHaveLength(1);
    });
    expect(await writes()[0]?.json()).toEqual({ value: null });
  });

  it('shows a 412 conflict and reloads the current value before saving again', async () => {
    let first = true;
    server.use(
      http.patch('/api/v1/admin/settings/:key', async ({ request }) => {
        const { value } = (await request.json()) as { value: unknown };
        if (first) {
          first = false;
          return HttpResponse.json(
            { code: 'version_conflict', current_version: 2, current: { value: 7 } },
            { status: 412 },
          );
        }
        return HttpResponse.json({
          key: 'jobs.limit',
          owner: 'jobs',
          description: 'Worker limit.',
          kind: 'value',
          admin_only: true,
          schema: { type: 'integer' },
          default: 4,
          value,
          effective: value,
          invalid: false,
          version: 3,
          updated_at: null,
          updated_by: null,
        });
      }),
    );
    const dialog = await openSetting('jobs.limit');
    await userEvent.click(within(dialog).getByRole('button', { name: 'Save' }));
    expect(await within(dialog).findByText('Changed by someone else')).toBeVisible();
    server.use(
      http.get('/api/v1/admin/settings/:key', () =>
        HttpResponse.json({
          key: 'jobs.limit',
          owner: 'jobs',
          description: 'Worker limit.',
          kind: 'value',
          admin_only: true,
          schema: { type: 'integer' },
          default: 4,
          value: 7,
          effective: 7,
          invalid: false,
          version: 2,
          updated_at: null,
          updated_by: null,
        }),
      ),
    );
    await userEvent.click(within(dialog).getByRole('button', { name: 'Reload' }));
    await waitFor(() => expect(within(dialog).getByLabelText('Setting value')).toHaveValue(7));
    await userEvent.click(within(dialog).getByRole('button', { name: 'Save' }));
    await waitFor(() => {
      expect(writes()).toHaveLength(2);
    });
    expect(writes()[1]?.headers.get('If-Match')).toBe('"2"');
  });

  it('shows server validation detail and the settings step-up prompt', async () => {
    server.use(
      http.patch('/api/v1/admin/settings/:key', () =>
        HttpResponse.json(
          {
            type: 'https://wrapt.example/problems/validation_failed',
            title: 'Invalid worker limit',
            status: 422,
            code: 'validation_failed',
            detail: 'The worker limit must be positive.',
          },
          { status: 422 },
        ),
      ),
    );
    const dialog = await openSetting('jobs.limit');
    await userEvent.click(within(dialog).getByRole('button', { name: 'Save' }));
    expect(await within(dialog).findByText('The worker limit must be positive.')).toBeVisible();
    server.resetHandlers();
    mockState.stepUpRequired = true;
    await userEvent.click(within(dialog).getByRole('button', { name: 'Save' }));
    expect(await within(dialog).findByText("Confirm it's you")).toBeVisible();
  });

  it('keeps settings writable during maintenance and switches maintenance off through the drawer (M1)', async () => {
    const dialog = await openSetting('system.maintenance');
    fireEvent.change(within(dialog).getByLabelText('Setting value'), {
      target: { value: '{"read_only":true,"message":"Maintenance drill"}' },
    });
    await userEvent.click(within(dialog).getByRole('button', { name: 'Save' }));
    await waitFor(() => {
      expect(maintenanceStore.getState().readOnly).toBe(true);
    });
    expect(within(dialog).getByRole('button', { name: 'Reset to default' })).toBeEnabled();
    fireEvent.change(within(dialog).getByLabelText('Setting value'), {
      target: { value: '{"read_only":false,"message":null}' },
    });
    await userEvent.click(within(dialog).getByRole('button', { name: 'Save' }));
    await waitFor(() => {
      expect(maintenanceStore.getState().readOnly).toBe(false);
    });
    expect(writes()).toHaveLength(2);
    expect(writes()[1]?.headers.get('If-Match')).toBe('"2"');
  });

  it('blocks settings offline even with the maintenance exemption', async () => {
    const dialog = await openSetting('tasks.enabled');
    act(() => {
      onlineManager.setOnline(false);
    });
    expect(within(dialog).getByRole('button', { name: 'Save' })).toBeDisabled();
    expect(within(dialog).getByRole('button', { name: 'Reset to default' })).toBeDisabled();
    expect(writes()).toHaveLength(0);
  });

  it('unblocks consumers, replays parked events and resets a cursor only after confirmation', async () => {
    await mount('?tab=events');
    const table = await screen.findByRole('table', { name: 'Event consumers' });
    const row = within(table).getByRole('row', { name: /search.index/ });
    await userEvent.click(within(row).getByRole('button', { name: 'Unblock' }));
    await waitFor(() => {
      expect(writes()).toHaveLength(1);
    });
    await userEvent.click(within(row).getByRole('button', { name: 'Replay parked' }));
    await waitFor(() => {
      expect(writes()).toHaveLength(2);
    });
    await userEvent.click(within(row).getByRole('button', { name: 'Reset cursor' }));
    const dialog = await screen.findByRole('dialog', { name: 'Reset consumer cursor?' });
    expect(writes()).toHaveLength(2);
    await userEvent.click(within(dialog).getByRole('button', { name: 'Reset cursor' }));
    await waitFor(() => {
      expect(writes()).toHaveLength(3);
    });
    expect(await writes()[2]?.json()).toEqual({ to_feed_seq: 120 });
  });

  it('filters dead letters, retries, explains hidden errors and confirms Skip with step-up', async () => {
    const { router } = await mount('?tab=events&dl_consumer=search.index&dl_state=open');
    const table = await screen.findByRole('table', { name: 'Dead letters' });
    expect(within(table).getByText("Hidden: the event's content is restricted")).toBeVisible();
    await userEvent.click(within(table).getByRole('button', { name: 'Retry' }));
    await waitFor(() => {
      expect(writes()).toHaveLength(1);
    });
    await choose('Dead-letter state', 'All');
    expect(router.state.location.search).toMatchObject({
      dl_state: 'all',
      dl_consumer: 'search.index',
    });
    const filteredTable = await screen.findByRole('table', { name: 'Dead letters' });
    await waitFor(() =>
      expect(within(filteredTable).getByRole('button', { name: 'Skip' })).toBeEnabled(),
    );
    await userEvent.click(within(filteredTable).getByRole('button', { name: 'Skip' }));
    const dialog = await screen.findByRole('dialog', { name: 'Skip this event?' });
    mockState.stepUpRequired = true;
    await userEvent.click(within(dialog).getByRole('button', { name: 'Skip event' }));
    expect(await within(dialog).findByText("Confirm it's you")).toBeVisible();
  });

  it('pauses and resumes queues', async () => {
    await mount('?tab=jobs');
    const table = await screen.findByRole('table', { name: 'Queues' });
    const row = within(table).getByRole('row', { name: /default/ });
    await userEvent.click(within(row).getByRole('button', { name: 'Pause' }));
    await userEvent.click(await within(row).findByRole('button', { name: 'Resume' }));
    await waitFor(() => {
      expect(writes()).toHaveLength(2);
    });
    expect(writes().map((r) => new URL(r.url).pathname)).toEqual([
      '/api/v1/admin/queues/default:pause',
      '/api/v1/admin/queues/default:resume',
    ]);
  });

  it('reads and writes job filters in the URL and request', async () => {
    const { router } = await mount(
      '?tab=jobs&job_queue=bulk&job_state=retryable&job_kind=search.backfill',
    );
    await screen.findByRole('table', { name: 'Jobs' });
    expect(
      requests.some((r) => new URL(r.url).searchParams.get('kind') === 'search.backfill'),
    ).toBe(true);
    fireEvent.change(screen.getByLabelText('Job kind'), { target: { value: 'events.replay' } });
    await waitFor(() => {
      expect(router.state.location.search).toMatchObject({
        job_kind: 'events.replay',
        job_queue: 'bulk',
        job_state: 'retryable',
      });
    });
  });

  it('offers exactly the six job states accepted by the API (m2)', async () => {
    await mount('?tab=jobs');
    await userEvent.click(await screen.findByRole('combobox', { name: 'Job state' }));
    const options = within(await screen.findByRole('listbox')).getAllByRole('option');
    expect(options.map((option) => option.textContent)).toEqual([
      'All states',
      'Available',
      'Running',
      'Retryable',
      'Completed',
      'Cancelled',
      'Discarded',
    ]);
  });

  it.each(['scheduled', 'unknown'])(
    'rejects the unknown job state %s with 400 invalid_query in the mock API (m2)',
    async (state) => {
      const result = await signed.api.request('GET', '/api/v1/admin/jobs', { query: { state } });
      expect(result.response.status).toBe(400);
      expect(result.error).toMatchObject({ code: 'invalid_query' });
    },
  );

  it('shows only job argument names and attempt codes, and cancels with step-up', async () => {
    await mount(`?tab=jobs&job=${jobId}`);
    const dialog = await screen.findByRole('dialog');
    expect(
      await within(dialog).findByText(
        'Arguments and error messages are not shown here; they can hold restricted content',
      ),
    ).toBeVisible();
    expect(within(dialog).getByText('kinds', { exact: true })).toBeVisible();
    expect(within(dialog).getByText('provider_unavailable')).toBeVisible();
    expect(dialog).not.toHaveTextContent('restricted-job-value');
    mockState.stepUpRequired = true;
    await userEvent.click(within(dialog).getByRole('button', { name: 'Cancel job' }));
    const confirm = await screen.findByRole('dialog', { name: 'Cancel job?' });
    await userEvent.click(within(confirm).getByRole('button', { name: 'Cancel job' }));
    expect(await within(confirm).findByText("Confirm it's you")).toBeVisible();
  });

  it('omits the Attempted fact when the job has no attempted_at timestamp', async () => {
    await mount(`?tab=jobs&job=${jobId}`);
    const dialog = await screen.findByRole('dialog');
    await within(dialog).findByText('provider_unavailable');
    expect(within(dialog).getByText('2 / 5', { exact: true })).toBeVisible();
    expect(within(dialog).queryByText('Attempted', { selector: 'dt' })).toBeNull();
  });

  it('shows the Attempted fact when the job has an attempted_at timestamp', async () => {
    const job = mockState.system.jobs.find((item) => item.id === jobId);
    if (!job) throw new Error('Missing job fixture');
    job.attempted_at = '2026-10-25T10:00:00Z';
    await mount(`?tab=jobs&job=${jobId}`);
    const dialog = await screen.findByRole('dialog');
    const attempted = await within(dialog).findByText('Attempted', { selector: 'dt' });
    expect(attempted.nextElementSibling).toHaveTextContent('25 Oct 2026');
  });

  it('shows an em dash for a running job with no finished_at in the table and drawer', async () => {
    await mount('?tab=jobs&job_state=running');
    const table = await screen.findByRole('table', { name: 'Jobs' });
    const row = within(table).getByRole('row', { name: /events.replay/ });
    expect.soft(within(row).getAllByRole('cell').at(-1)).toHaveTextContent(/^—$/);
    await userEvent.click(within(row).getByRole('button', { name: 'events.replay' }));
    const dialog = await screen.findByRole('dialog');
    const finished = await within(dialog).findByText('Finished', { selector: 'dt' });
    expect(finished.nextElementSibling).toHaveTextContent(/^—$/);
  });

  it.each(['retryable', 'discarded', 'cancelled'])(
    'offers Retry for a %s job (m1)',
    async (state) => {
      await mount(`?tab=jobs&job_state=${state}`);
      const table = await screen.findByRole('table', { name: 'Jobs' });
      await userEvent.click(within(table).getByRole('button', { name: 'search.backfill' }));
      const dialog = await screen.findByRole('dialog');
      await userEvent.click(await within(dialog).findByRole('button', { name: 'Retry job' }));
      await waitFor(() => {
        expect(writes()).toHaveLength(1);
      });
      expect(new URL(writes()[0]?.url ?? '').pathname).toMatch(/:retry$/);
    },
  );

  it('opens workflows with steps, signal names and jobs and cancels with a reason and step-up', async () => {
    await mount(`?tab=jobs&workflow=${workflowId}`);
    const dialog = await screen.findByRole('dialog');
    expect(await within(dialog).findByText('await_approval')).toBeVisible();
    expect(within(dialog).getByText('approved', { exact: true })).toBeVisible();
    expect(within(dialog).getByRole('button', { name: 'search.backfill' })).toBeVisible();
    await userEvent.click(within(dialog).getByRole('button', { name: 'Cancel workflow' }));
    const confirm = await screen.findByRole('dialog', { name: 'Cancel workflow?' });
    fireEvent.change(within(confirm).getByLabelText('Reason'), {
      target: { value: 'Superseded by a new run' },
    });
    mockState.stepUpRequired = true;
    await userEvent.click(within(confirm).getByRole('button', { name: 'Cancel workflow' }));
    expect(await within(confirm).findByText("Confirm it's you")).toBeVisible();
    expect(await writes()[0]?.json()).toEqual({ reason: 'Superseded by a new run' });
  });

  it.each([null, 'task', 'note'])(
    'reindexes provider kind %s (null means all) with the selected mode and links to the job',
    async (kind) => {
      const { router } = await mount('?tab=search');
      const table = await screen.findByRole('table', { name: 'Search kinds' });
      expect(within(table).getByRole('cell', { name: 'task' })).toBeVisible();
      expect(within(table).getByRole('cell', { name: 'note' })).toBeVisible();
      await choose('Reindex mode', 'Missing only');
      await userEvent.click(
        kind
          ? within(within(table).getByRole('row', { name: new RegExp(`^${kind}\\b`) })).getByRole(
              'button',
              {
                name: 'Reindex',
              },
            )
          : screen.getByRole('button', { name: 'Reindex all' }),
      );
      const link = await screen.findByRole('link', { name: /View job/ });
      expect(await writes()[0]?.json()).toEqual(
        kind ? { mode: 'missing', kinds: [kind] } : { mode: 'missing' },
      );
      await userEvent.click(link);
      await waitFor(() => {
        expect(router.state.location.search).toMatchObject({
          tab: 'jobs',
          job: mockState.system.jobs[0]?.id,
        });
      });
    },
  );

  it.each(['events', 'jobs', 'search'])(
    'disables %s actions during read-only maintenance',
    async (tab) => {
      maintenanceStore.getState().setMaintenance({ read_only: true });
      await mount(`?tab=${tab}`);
      await screen.findByRole('table', {
        name: tab === 'events' ? 'Event consumers' : tab === 'jobs' ? 'Queues' : 'Search kinds',
      });
      const names =
        tab === 'events'
          ? ['Unblock', 'Reset cursor', 'Replay parked']
          : tab === 'jobs'
            ? ['Pause', 'Resume']
            : ['Reindex all', 'Reindex'];
      for (const name of names)
        for (const button of screen.getAllByRole('button', { name })) expect(button).toBeDisabled();
      expect(screen.getByText(/Read-only maintenance: changes/)).toBeVisible();
      expect(writes()).toHaveLength(0);
    },
  );

  it('opens a setting row with Enter, closes with Escape and keeps the focused row', async () => {
    const user = userEvent.setup();
    const { router } = await mount();
    const row = await screen.findByRole('row', { name: /tasks.enabled/ });
    expect(row).toHaveAttribute('tabindex', '0');
    row.focus();
    await user.keyboard('{Enter}');
    await screen.findByRole('dialog', { name: 'tasks.enabled' });
    await user.keyboard('{Escape}');
    await waitFor(() => {
      expect(screen.queryByRole('dialog', { name: 'tasks.enabled' })).toBeNull();
    });
    expect(router.state.location.search).not.toHaveProperty('setting', 'tasks.enabled');
    await waitFor(() => expect(row).toHaveFocus());
  });

  it('resets a cursor to a chosen position and handles step-up without closing the confirmation', async () => {
    await mount('?tab=events');
    const row = await screen.findByRole('row', { name: /search.index/ });
    await userEvent.click(within(row).getByRole('button', { name: 'Reset cursor' }));
    const dialog = await screen.findByRole('dialog', { name: 'Reset consumer cursor?' });
    await choose('Reset target', 'To a position');
    fireEvent.change(within(dialog).getByLabelText('Feed position'), { target: { value: '121' } });
    expect(within(dialog).getByRole('button', { name: 'Reset cursor' })).toBeDisabled();
    fireEvent.change(within(dialog).getByLabelText('Feed position'), { target: { value: '100' } });
    mockState.stepUpRequired = true;
    await userEvent.click(within(dialog).getByRole('button', { name: 'Reset cursor' }));
    expect(await within(dialog).findByText("Confirm it's you")).toBeVisible();
    expect(await writes()[0]?.json()).toEqual({ to_feed_seq: 100 });
    mockState.stepUpRequired = false;
    await userEvent.click(within(dialog).getByRole('button', { name: 'Reset cursor' }));
    await waitFor(() => {
      expect(screen.queryByRole('dialog', { name: 'Reset consumer cursor?' })).toBeNull();
    });
    expect(mockState.system.consumers.find((c) => c.name === 'search.index')?.last_feed_seq).toBe(
      100,
    );
  });

  it('skips a dead letter after confirmation and refreshes the open list', async () => {
    await mount('?tab=events&dl_consumer=search.index');
    const table = await screen.findByRole('table', { name: 'Dead letters' });
    await userEvent.click(within(table).getByRole('button', { name: 'Skip' }));
    expect(writes()).toHaveLength(0);
    const dialog = await screen.findByRole('dialog', { name: 'Skip this event?' });
    await userEvent.click(within(dialog).getByRole('button', { name: 'Skip event' }));
    await waitFor(() => {
      expect(screen.queryByRole('dialog', { name: 'Skip this event?' })).toBeNull();
    });
    expect(await screen.findByText('No dead letters match these filters')).toBeVisible();
    expect(mockState.system.deadLetters[0]?.resolved_at).toBeTruthy();
  });

  it('retries a visible dead letter to resolution and removes it from the open list', async () => {
    await mount('?tab=events&dl_consumer=inbox.deliver');
    const table = await screen.findByRole('table', { name: 'Dead letters' });
    await userEvent.click(within(table).getByRole('button', { name: 'Retry' }));
    expect(await screen.findByText('No dead letters match these filters')).toBeVisible();
    expect(mockState.system.deadLetters[1]?.resolved_at).toBeTruthy();
  });

  it('cancels a workflow with a reason and refreshes its state', async () => {
    await mount(`?tab=jobs&workflow=${workflowId}`);
    const dialog = await screen.findByRole('dialog', { name: 'search.refresh' });
    await userEvent.click(await within(dialog).findByRole('button', { name: 'Cancel workflow' }));
    const confirm = await screen.findByRole('dialog', { name: 'Cancel workflow?' });
    expect(within(confirm).getByRole('button', { name: 'Cancel workflow' })).toBeDisabled();
    fireEvent.change(within(confirm).getByLabelText('Reason'), { target: { value: 'Superseded' } });
    await userEvent.click(within(confirm).getByRole('button', { name: 'Cancel workflow' }));
    await waitFor(() => {
      expect(screen.queryByRole('dialog', { name: 'Cancel workflow?' })).toBeNull();
    });
    expect((await within(dialog).findAllByText('Cancelled', { exact: true }))[0]).toBeVisible();
    expect(within(dialog).queryByRole('button', { name: 'Cancel workflow' })).toBeNull();
  });

  it('blocks all other System writes offline, including an already-open confirmation', async () => {
    await mount('?tab=events&dl_consumer=search.index');
    const row = await screen.findByRole('row', { name: /search.index Blocked/ });
    await userEvent.click(within(row).getByRole('button', { name: 'Reset cursor' }));
    const dialog = await screen.findByRole('dialog', { name: 'Reset consumer cursor?' });
    act(() => {
      onlineManager.setOnline(false);
    });
    expect(within(dialog).getByRole('button', { name: 'Reset cursor' })).toBeDisabled();
    expect(writes()).toHaveLength(0);
  });

  it('denies members without fetching System data', async () => {
    await renderShell('/admin/system', { role: 'member', api: signed.api });
    expect(await screen.findByRole('heading', { name: 'Admin is for admins' })).toBeVisible();
    expect(requests).toHaveLength(0);
  });
});
