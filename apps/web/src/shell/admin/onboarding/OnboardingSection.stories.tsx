import type { Meta, StoryObj } from '@storybook/react-vite';
import { expect, within } from 'storybook/test';
import { answer, createStoryApi, withQueries } from '@/shell/states/story-support';
import { createFixtureServices } from '@/test/fixtures/services';
import { withShell } from '@/test/with-shell';
import type { OnboardingStepList } from './api';
import { OnboardingSection } from './OnboardingSection';

const meta = {
  title: 'Shell/Admin/Onboarding',
  component: OnboardingSection,
  parameters: { layout: 'padded' },
} satisfies Meta<typeof OnboardingSection>;
export default meta;
type Story = StoryObj<typeof meta>;

const LIST: OnboardingStepList = {
  items: [
    {
      id: 'google',
      title: 'Connect Google',
      description: 'Calendar and Meet recordings.',
      owner: 'core',
      available: true,
      policy: 'required',
      default_policy: 'optional',
      kind: 'connection',
      provider: 'google',
    },
    {
      id: 'acme',
      title: 'Add your personal Acme key',
      description: 'Your agent threads use this key.',
      owner: 'core',
      available: true,
      policy: 'required',
      default_policy: 'optional',
      kind: 'connection',
      provider: 'acme',
    },
    {
      id: 'granola',
      title: 'Share your Granola notes with Wrapt',
      description: 'Add your meeting notes to the Wrapt folder.',
      owner: 'meetings',
      available: true,
      policy: 'optional',
      default_policy: 'optional',
      kind: 'self_report',
      provider: null,
    },
    {
      id: 'github',
      title: 'Connect your GitHub account',
      description: 'Show your name on your pull requests.',
      owner: 'core',
      available: false,
      policy: 'off',
      default_policy: 'optional',
      kind: 'connection',
      provider: 'github_user',
    },
  ],
};

export const List: Story = {
  decorators: (() => {
    const services = createFixtureServices({
      role: 'admin',
      api: createStoryApi({ 'GET /api/v1/admin/onboarding/steps': () => answer(LIST) }),
    });
    return [withQueries(services), withShell({ services, url: '/admin/onboarding' })];
  })(),
  play: async ({ canvasElement }) => {
    const table = within(await within(canvasElement).findByRole('table', { name: 'Steps' }));
    await expect(table.getByText('Connect Google')).toBeVisible();
    await expect(table.getByText('Not available')).toBeVisible();
    await expect(table.getAllByRole('group')).toHaveLength(4);
  },
};
