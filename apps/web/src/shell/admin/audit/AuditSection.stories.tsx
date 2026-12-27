import { unwrap } from '@wrapt/api-client/query';
import type { Meta, StoryObj } from '@storybook/react-vite';
import { expect, screen, userEvent, within } from 'storybook/test';
import {
  AUDIT_IDS,
  auditDetailFixture,
  auditEventTypes,
  initialAuditEntries,
} from '@/mocks/admin-fixtures';
import { MOCK_USERS } from '@/mocks/fixtures';
import { endMockSession, startMockSession } from '@/mocks/state';
import { resetMockTasks, resolveMockTaskRef } from '@/mocks/tasks';
import { seedDemoTasks } from '@/mocks/tasks-demo';
import {
  answer,
  createStoryApi,
  problem,
  withQueries,
  type StoryRoutes,
} from '@/shell/states/story-support';
import { createFixtureServices } from '@/test/fixtures/services';
import { withShell } from '@/test/with-shell';
import { AuditSection } from './AuditSection';
import type { exportAudit } from './api';

const meta = {
  title: 'Shell/Admin/Audit',
  component: AuditSection,
  parameters: { layout: 'padded' },
  beforeEach: () => {
    const viewer = MOCK_USERS[0];
    if (!viewer) throw new globalThis.Error('Missing story viewer');
    startMockSession(viewer.user.id);
    seedDemoTasks();
    return () => {
      resetMockTasks();
      endMockSession();
    };
  },
} satisfies Meta<typeof AuditSection>;
export default meta;
type Story = StoryObj<typeof meta>;
const now = Date.parse('2026-10-25T12:00:00Z');

function servicesFor(id = AUDIT_IDS.updated as string, overrides: StoryRoutes = {}) {
  const services = createFixtureServices({
    role: 'admin',
    api: createStoryApi({
      'GET /api/v1/admin/audit': () =>
        answer({ items: initialAuditEntries(now), next_cursor: null }),
      'GET /api/v1/admin/audit/{id}': () => answer(auditDetailFixture(id, now)),
      'GET /api/v1/admin/events/types': () => answer(auditEventTypes),
      'GET /api/v1/users:batchGet': () =>
        answer({
          items: MOCK_USERS.map(({ user }) => ({
            id: user.id,
            display_name: user.display_name,
            handle: user.handle,
            avatar_url: null,
            active: true,
          })),
        }),
      ...overrides,
    }),
  });
  const resolve = services.refs.resolve;
  services.refs.resolve = (ref, options) => {
    if (!/^T-\d+$/i.test(ref)) return resolve(ref, options);
    // As the HTTP resolver does: absent members are absent fields, not `null`.
    const { redirected_from, project, ...task } = resolveMockTaskRef(ref);
    return Promise.resolve({
      ...task,
      ...(redirected_from ? { redirected_from } : {}),
      ...(project ? { project } : {}),
    });
  };
  return services;
}
function decoratorsFor(services: ReturnType<typeof servicesFor>, query = '') {
  return [withQueries(services), withShell({ services, url: `/admin/audit${query}` })];
}
const list = servicesFor();
export const List: Story = {
  decorators: decoratorsFor(list),
  play: async ({ canvasElement }) => {
    const view = within(canvasElement);
    await expect(await view.findByRole('table', { name: 'Audit entries' })).toBeVisible();
    await expect(await view.findByText('Agent for Maya Lind')).toBeVisible();
    await expect(
      (await view.findAllByRole('link', { name: 'T-311 Make task imports resumable' }))[0],
    ).toBeVisible();
  },
};

const drawer = servicesFor();
export const DrawerWithChain: Story = {
  decorators: decoratorsFor(drawer, `?entry=${AUDIT_IDS.updated}`),
  play: async () => {
    const view = within(await screen.findByRole('dialog'));
    await expect(await view.findByText('Wrapt example browser')).toBeVisible();
    await expect(view.getByRole('region', { name: 'Causation chain' })).toBeVisible();
    await expect(
      await within(view.getByRole('region', { name: 'Causation chain' })).findByRole('link', {
        name: 'T-311 Make task imports resumable',
      }),
    ).toBeVisible();
    await expect(view.getByRole('heading', { name: 'Same request' })).toBeVisible();
  },
};

const hidden = servicesFor(AUDIT_IDS.hidden);
export const HiddenPayload: Story = {
  decorators: decoratorsFor(hidden, `?entry=${AUDIT_IDS.hidden}`),
  play: async () => {
    await expect(
      await within(await screen.findByRole('dialog')).findByText(
        'Event payload is hidden. You do not have access to this content.',
      ),
    ).toBeVisible();
  },
};

const stepUp = servicesFor(AUDIT_IDS.updated, {
  'POST /api/v1/admin/audit:export': () => problem(403, 'step_up_required'),
});
const storyExporter: typeof exportAudit = async (api, filters, format) =>
  unwrap(
    await api.request<{ blob: Blob; filename: string }>('POST', '/api/v1/admin/audit:export', {
      body: { ...filters, format },
    }),
  );
export const ExportStepUp: Story = {
  args: { exporter: storyExporter },
  decorators: decoratorsFor(stepUp),
  play: async ({ canvasElement }) => {
    const view = within(canvasElement);
    await userEvent.click(view.getByRole('button', { name: 'Export' }));
    await userEvent.click(await screen.findByRole('menuitem', { name: 'CSV' }));
    await expect(await view.findByText("Confirm it's you")).toBeVisible();
  },
};

const empty = servicesFor(AUDIT_IDS.updated, {
  'GET /api/v1/admin/audit': () => answer({ items: [], next_cursor: null }),
});
export const Empty: Story = {
  decorators: decoratorsFor(empty),
  play: async ({ canvasElement }) => {
    await expect(
      await within(canvasElement).findByText('No audit entries match these filters'),
    ).toBeVisible();
  },
};
const error = servicesFor(AUDIT_IDS.updated, {
  'GET /api/v1/admin/audit': () => problem(500, 'internal'),
});
export const Error: Story = {
  decorators: decoratorsFor(error),
  play: async ({ canvasElement }) => {
    await expect(
      await within(canvasElement).findByText("Couldn't load audit entries"),
    ).toBeVisible();
  },
};
