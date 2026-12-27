import type { Meta, StoryObj } from '@storybook/react-vite';
import { expect, within } from 'storybook/test';
import { MOCK_USERS } from '@/mocks/fixtures';
import { createStoryApi, problem, withQueries } from '@/shell/states/story-support';
import { createFixtureServices } from '@/test/fixtures/services';
import { withShell } from '@/test/with-shell';
import { meQuery } from './queries';
import { ProfileSection } from './ProfileSection';

const maya = MOCK_USERS[0];
if (!maya) throw new Error('fixture user missing');
const me = {
  user: maya.user,
  role: maya.role,
  data_classes: maya.dataClasses,
  onboarding: { state: 'done' as const },
};

const meta = {
  title: 'Shell/Settings/Profile',
  component: ProfileSection,
  parameters: { layout: 'padded' },
} satisfies Meta<typeof ProfileSection>;
export default meta;

type Story = StoryObj<typeof meta>;

const services = createFixtureServices({ role: 'admin' });

/** Read only: name, handle, email, time zone and role from `GET /api/v1/me`. */
export const Default: Story = {
  decorators: [
    withQueries(services, (client) => {
      client.setQueryData(meQuery(services.api).queryKey, me);
    }),
    withShell({ services, url: '/settings/profile' }),
  ],
  play: async ({ canvasElement }) => {
    const view = within(canvasElement);
    await expect(await view.findByText('Maya Lind')).toBeVisible();
    await expect(view.getByText('Europe/Berlin')).toBeVisible();
  },
};

const loadingServices = createFixtureServices({ role: 'admin', api: createStoryApi({}) });

export const Loading: Story = {
  decorators: [
    withQueries(loadingServices),
    withShell({ services: loadingServices, url: '/settings/profile' }),
  ],
  play: async ({ canvasElement }) => {
    await expect(await within(canvasElement).findByText(/Loading your profile/)).toBeVisible();
  },
};

const failingServices = createFixtureServices({
  role: 'admin',
  api: createStoryApi({ 'GET /api/v1/me': () => problem(500, 'internal') }),
});

export const LoadFailed: Story = {
  decorators: [
    withQueries(failingServices),
    withShell({ services: failingServices, url: '/settings/profile' }),
  ],
  play: async ({ canvasElement }) => {
    const view = within(canvasElement);
    await expect(await view.findByText("Couldn't load your profile")).toBeVisible();
    await expect(view.getByRole('button', { name: 'Retry' })).toBeVisible();
  },
};
