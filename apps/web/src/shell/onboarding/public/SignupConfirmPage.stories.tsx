import type { Meta, StoryObj } from '@storybook/react-vite';
import { expect, screen, userEvent } from 'storybook/test';
import { createFakeLocation } from '@/boot/location';
import { AuthPage } from './AuthCard';
import type { AuthOptions } from './auth-api';
import { baseOptions, fakePublicApi } from './fixtures';
import { SignupConfirmPage } from './SignupConfirmPage';

interface Args {
  options: Partial<AuthOptions>;
  hash?: string;
}

const meta = {
  title: 'Shell/Onboarding/SignupConfirmPage',
  parameters: { layout: 'fullscreen' },
  render: ({ options, hash = '#token=tok_example' }: Args) => (
    <AuthPage>
      <SignupConfirmPage
        api={
          fakePublicApi({
            'GET /auth/options': { data: { ...baseOptions, signup_email: true, ...options } },
            'POST /auth/signup/confirm': { data: { status: 'pending' } },
          }).api
        }
        location={createFakeLocation(`/signup/confirm${hash}`)}
        replaceUrl={() => undefined}
      />
    </AuthPage>
  ),
} satisfies Meta<Args>;
export default meta;

type Story = StoryObj<typeof meta>;

/** Domain mode: a name and a password. */
export const DomainPassword: Story = { args: { options: { signup: 'domain' } } };

/** Approval mode: confirm only. */
export const ApprovalConfirm: Story = { args: { options: { signup: 'approval' } } };

/** Approval mode after Confirm: the request is with an administrator. */
export const ApprovalPending: Story = {
  args: { options: { signup: 'approval' } },
  play: async () => {
    await userEvent.click(await screen.findByRole('button', { name: 'Confirm' }));
    await expect(
      await screen.findByRole('heading', { name: 'Your request was sent' }),
    ).toBeVisible();
  },
};

/** The page was opened without the emailed link. */
export const NoLink: Story = { args: { options: { signup: 'domain' }, hash: '' } };
