import type { Meta, StoryObj } from '@storybook/react-vite';
import { expect, userEvent, within } from 'storybook/test';
import { demoStatus, instanceView, serverSteps, stepRow } from '@/shell/setup/fixtures';
import {
  answer,
  createStoryApi,
  problem,
  withQueries,
  type StoryRoutes,
} from '@/shell/states/story-support';
import { createFixtureServices } from '@/test/fixtures/services';
import { withShell } from '@/test/with-shell';
import { InstanceSection } from './InstanceSection';

const meta = {
  title: 'Shell/Admin/Instance',
  component: InstanceSection,
  parameters: { layout: 'padded' },
} satisfies Meta<typeof InstanceSection>;
export default meta;

type Story = StoryObj<typeof meta>;

const steps = [
  ...serverSteps().map((s) => (s.id === 'instance' ? { ...s, state: 'done' as const } : s)),
  stepRow('mail', 6, { title: 'Mail', description: 'Invites and reset links go by email.' }),
];

const routes = (extra: StoryRoutes = {}): StoryRoutes => ({
  'GET /api/v1/admin/instance': () => answer(instanceView({ name: 'Acme' })),
  'GET /api/v1/admin/instance/steps': () => answer({ items: steps }),
  'GET /api/v1/admin/demo': () => answer(demoStatus()),
  ...extra,
});

const servicesFor = (extra: StoryRoutes = {}) =>
  createFixtureServices({ role: 'admin', api: createStoryApi(routes(extra)) });

const usual = servicesFor();

/** Setup pending: the checklist with a done row and open ones, and the demo dataset not applied. */
export const Default: Story = {
  decorators: [withQueries(usual), withShell({ services: usual, url: '/admin/instance' })],
  play: async ({ canvasElement }) => {
    const view = within(canvasElement);
    await expect(await view.findByText('Setup pending')).toBeVisible();
    await expect(view.getAllByRole('link', { name: 'Open' }).length).toBeGreaterThan(0);
    await expect(view.getByRole('button', { name: 'Apply demo data' })).toBeVisible();
  },
};

const complete = servicesFor({
  'GET /api/v1/admin/instance': () =>
    answer(instanceView({ name: 'Acme', setup_state: 'complete' })),
  'GET /api/v1/admin/instance/steps': () =>
    answer({
      items: steps.map((s) => ({
        ...s,
        state: s.id === 'plugins' ? ('dismissed' as const) : ('done' as const),
      })),
    }),
  'GET /api/v1/admin/demo': () => answer(demoStatus({ tasks: 12, notes: 6 })),
});

/** Setup complete, one step dismissed (Reopen), and the demo dataset applied (Remove). */
export const Complete: Story = {
  decorators: [withQueries(complete), withShell({ services: complete, url: '/admin/instance' })],
  play: async ({ canvasElement }) => {
    const view = within(canvasElement);
    await expect(await view.findByText('Setup complete')).toBeVisible();
    await expect(view.getByRole('button', { name: 'Reopen' })).toBeVisible();
    await expect(view.getByRole('button', { name: 'Remove demo data' })).toBeVisible();
  },
};

const completeBy = (by: { display_name: string } | null) =>
  servicesFor({
    'GET /api/v1/admin/instance': () =>
      answer(
        instanceView({
          name: 'Acme',
          setup_state: 'complete',
          completed_at: '2026-10-14T09:00:00Z',
          completed_by: by,
        }),
      ),
    'GET /api/v1/admin/demo': () => answer(demoStatus()),
  });

const named = completeBy({ display_name: 'Maya Lind' });

/** Setup finished: the status line says when and by whom. */
export const SetUpByName: Story = {
  decorators: [withQueries(named), withShell({ services: named, url: '/admin/instance' })],
  play: async ({ canvasElement }) => {
    await expect(
      await within(canvasElement).findByText(/Set up on 14 Oct 2026 by Maya Lind\./),
    ).toBeVisible();
  },
};

const unrecorded = completeBy(null);

/** Setup finished before the person was recorded: only the date. */
export const SetUpByUnknown: Story = {
  decorators: [
    withQueries(unrecorded),
    withShell({ services: unrecorded, url: '/admin/instance' }),
  ],
  play: async ({ canvasElement }) => {
    await expect(
      await within(canvasElement).findByText(/Who finished setup was not recorded\./),
    ).toBeVisible();
  },
};

const kept = servicesFor({
  'GET /api/v1/admin/demo': () => answer(demoStatus({ tasks: 12, notes: 6 })),
  'POST /api/v1/admin/demo:remove': () =>
    answer({
      modules: [
        { module: 'tasks', created: 0, removed: 10, kept: 2, error: null, skipped: null },
        { module: 'notes', created: 0, removed: 6, kept: 0, error: null, skipped: null },
      ],
    }),
});

/** Removing the demo data lists the items kept because people edited them. */
export const KeptItems: Story = {
  decorators: [withQueries(kept), withShell({ services: kept, url: '/admin/instance' })],
  play: async ({ canvasElement }) => {
    const view = within(canvasElement);
    await userEvent.click(await view.findByRole('button', { name: 'Remove demo data' }));
    await expect(await view.findByText('2 tasks kept: edited by people')).toBeVisible();
  },
};

const stepUp = servicesFor({
  'POST /api/v1/admin/instance/steps/{id}:dismiss': () => problem(403, 'step_up_required'),
});

/** A change that needs a recent sign-in shows the shared prompt. */
export const StepUpRequired: Story = {
  decorators: [withQueries(stepUp), withShell({ services: stepUp, url: '/admin/instance' })],
  play: async ({ canvasElement }) => {
    const view = within(canvasElement);
    const [dismiss] = await view.findAllByRole('button', { name: 'Dismiss' });
    if (dismiss === undefined) throw new Error('no Dismiss button');
    await userEvent.click(dismiss);
    await expect(await view.findByText("Confirm it's you")).toBeVisible();
  },
};
