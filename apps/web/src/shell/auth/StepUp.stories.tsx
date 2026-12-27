import type { Meta, StoryObj } from '@storybook/react-vite';
import { expect, within } from 'storybook/test';
import { createFixtureServices } from '@/test/fixtures/services';
import { withShell } from '@/test/with-shell';
import { StepUpPrompt } from './StepUp';

const meta = {
  title: 'Shell/Auth/StepUp',
  component: StepUpPrompt,
  parameters: { layout: 'padded' },
  decorators: [withShell({ services: createFixtureServices({ role: 'member' }) })],
} satisfies Meta<typeof StepUpPrompt>;
export default meta;

type Story = StoryObj<typeof meta>;

/** "Confirm it's you": the link goes to sign-in and comes back to where the person was. */
export const Prompt: Story = {
  args: { returnTo: '/settings/tokens' },
  play: async ({ canvasElement }) => {
    const view = within(canvasElement);
    await expect(view.getByText("Confirm it's you")).toBeVisible();
    await expect(view.getByRole('link', { name: 'Sign in again' })).toHaveAttribute(
      'href',
      '/auth/login?step_up=1&return=%2Fsettings%2Ftokens',
    );
  },
};
