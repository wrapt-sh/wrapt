import type { Meta, StoryObj } from '@storybook/react-vite';
import { expect, screen, userEvent, within } from 'storybook/test';
import { initialSystemState, SYSTEM_IDS } from '@/mocks/admin-fixtures';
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
import { SystemSection } from './SystemSection';

const meta = {
  title: 'Shell/Admin/System',
  component: SystemSection,
  parameters: { layout: 'padded' },
  beforeEach: () => {
    const viewer = MOCK_USERS[0];
    if (!viewer) throw new Error('Missing story viewer');
    startMockSession(viewer.user.id);
    seedDemoTasks();
    return () => {
      resetMockTasks();
      endMockSession();
    };
  },
} satisfies Meta<typeof SystemSection>;
export default meta;
type Story = StoryObj<typeof meta>;

function decoratorsFor(query = '', overrides: StoryRoutes = {}) {
  const state = initialSystemState();
  const services = createFixtureServices({
    role: 'admin',
    api: createStoryApi({
      'GET /api/v1/admin/settings': () => answer({ items: state.settings }),
      'GET /api/v1/admin/settings/{key}': () =>
        answer(state.settings.find((setting) => query.includes(setting.key))),
      'GET /api/v1/admin/events/consumers': () => answer({ items: state.consumers }),
      'GET /api/v1/admin/events/dead-letters': () =>
        answer({
          items: query.includes('dl_consumer=search.index')
            ? state.deadLetters.slice(0, 1)
            : state.deadLetters,
          next_cursor: null,
        }),
      'GET /api/v1/admin/queues': () => answer({ items: state.queues }),
      'GET /api/v1/admin/jobs': () => answer({ items: state.jobs, next_cursor: null }),
      'GET /api/v1/admin/jobs/{id}': () => answer(state.jobs[0]),
      'GET /api/v1/admin/workflows': () =>
        answer({ items: state.workflows.map((workflow) => workflow.run) }),
      'GET /api/v1/admin/workflows/{id}': () => answer(state.workflows[0]),
      'GET /api/v1/admin/search/kinds': () => answer({ items: state.searchKinds }),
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
      'POST /api/v1/admin/events/dead-letters/{id}:skip': () => problem(403, 'step_up_required'),
      'POST /api/v1/admin/search:reindex': () => answer({ job_id: SYSTEM_IDS.job }, 202),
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
  return [withQueries(services), withShell({ services, url: `/admin/system${query}` })];
}
export const Settings: Story = {
  decorators: decoratorsFor(),
  play: async ({ canvasElement }) => {
    const view = within(canvasElement);
    await expect(await view.findByRole('table', { name: 'Runtime settings' })).toBeVisible();
    await expect(await view.findByText('Maya Lind')).toBeVisible();
  },
};
export const GateEditor: Story = {
  decorators: decoratorsFor('?setting=events.enabled'),
  play: async () => {
    const dialog = within(await screen.findByRole('dialog'));
    await expect(await dialog.findByRole('switch', { name: 'Everyone' })).toBeVisible();
    await expect(await dialog.findByRole('combobox', { name: 'Users' })).toBeVisible();
  },
};
export const BlockedConsumer: Story = {
  decorators: decoratorsFor('?tab=events'),
  play: async ({ canvasElement }) => {
    const view = within(canvasElement);
    const table = within(await view.findByRole('table', { name: 'Event consumers' }));
    await expect(table.getByText('Blocked', { exact: true })).toBeVisible();
    await expect(table.getByRole('button', { name: 'Unblock' })).toBeEnabled();
  },
};
export const DeadLetter: Story = {
  decorators: decoratorsFor('?tab=events&dl_consumer=search.index&dl_state=open'),
  play: async ({ canvasElement }) => {
    const view = within(canvasElement);
    const table = within(await view.findByRole('table', { name: 'Dead letters' }));
    await expect(table.getByText("Hidden: the event's content is restricted")).toBeVisible();
    await expect(
      await table.findByRole('link', { name: 'T-311 Make task imports resumable' }),
    ).toBeVisible();
    await userEvent.click(table.getByRole('button', { name: 'Skip' }));
    const dialog = within(await screen.findByRole('dialog'));
    await userEvent.click(dialog.getByRole('button', { name: 'Skip event' }));
    await expect(await dialog.findByText("Confirm it's you")).toBeVisible();
  },
};
export const PausedQueue: Story = {
  decorators: decoratorsFor('?tab=jobs'),
  play: async ({ canvasElement }) => {
    const table = within(await within(canvasElement).findByRole('table', { name: 'Queues' }));
    await expect(table.getByText('Paused', { exact: true })).toBeVisible();
    await expect(table.getByRole('button', { name: 'Resume' })).toBeEnabled();
  },
};
export const JobMetadata: Story = {
  decorators: decoratorsFor(`?tab=jobs&job=${SYSTEM_IDS.job}`),
  play: async () => {
    const dialog = within(await screen.findByRole('dialog'));
    await expect(await dialog.findByText('provider_unavailable')).toBeVisible();
    await expect(dialog.queryByText('Attempted', { selector: 'dt' })).toBeNull();
    await expect(
      dialog.getByText('Finished', { selector: 'dt' }).nextElementSibling,
    ).toHaveTextContent(/^—$/);
    await expect(
      dialog.getByText(
        'Arguments and error messages are not shown here; they can hold restricted content',
      ),
    ).toBeVisible();
  },
};
export const WorkflowMetadata: Story = {
  decorators: decoratorsFor(`?tab=jobs&workflow=${SYSTEM_IDS.workflow}`),
  play: async () => {
    const dialog = within(await screen.findByRole('dialog'));
    await expect(await dialog.findByRole('table', { name: 'Workflow steps' })).toBeVisible();
    await expect(dialog.getByText('approved', { exact: true })).toBeVisible();
    await expect(
      await dialog.findByRole('link', { name: 'T-311 Make task imports resumable' }),
    ).toBeVisible();
  },
};
export const Search: Story = {
  decorators: decoratorsFor('?tab=search'),
  play: async ({ canvasElement }) => {
    const view = within(canvasElement);
    const table = within(await view.findByRole('table', { name: 'Search kinds' }));
    await expect(table.getByRole('cell', { name: 'task' })).toBeVisible();
    await expect(table.getByRole('cell', { name: 'note' })).toBeVisible();
    await userEvent.click(view.getByRole('button', { name: 'Reindex all' }));
    await expect(await view.findByRole('link', { name: 'View job' })).toBeVisible();
  },
};
export const EmptySettings: Story = {
  decorators: decoratorsFor('', { 'GET /api/v1/admin/settings': () => answer({ items: [] }) }),
  play: async ({ canvasElement }) => {
    await expect(await within(canvasElement).findByText('No runtime settings')).toBeVisible();
  },
};
export const ReadError: Story = {
  decorators: decoratorsFor('?tab=search', {
    'GET /api/v1/admin/search/kinds': () => problem(500, 'internal'),
  }),
  play: async ({ canvasElement }) => {
    await expect(
      await within(canvasElement).findByText("Couldn't load search kinds"),
    ).toBeVisible();
  },
};
