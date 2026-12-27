import type { Meta, StoryObj } from '@storybook/react-vite';
import { expect, fn, screen } from 'storybook/test';
import { Checklist } from './Checklist';
import { AuthPage } from './public/AuthCard';
import type { OnboardingStep, OnboardingView } from './types';

const step = (id: string, title: string, over: Partial<OnboardingStep> = {}): OnboardingStep => ({
  id,
  title,
  required: id !== 'granola',
  status: 'todo',
  account: null,
  connection_id: null,
  reason: null,
  owner: 'core',
  policy: id === 'granola' ? 'optional' : 'required',
  kind: id === 'granola' ? 'self_report' : 'connection',
  provider: id === 'granola' ? null : id,
  description: null,
  ...over,
});
const google = (over: Partial<OnboardingStep> = {}) => step('google', 'Connect Google', over);
const acme = (over: Partial<OnboardingStep> = {}) =>
  step('acme', 'Add your personal Acme key', {
    description: 'Your agent threads use this key to read and write Acme as you.',
    provider_name: 'Acme',
    action_label: 'Add your Acme key',
    hint: 'You enter the base URL and a token. The token is write-only: Wrapt never shows it back.',
    waits_for: 'google',
    icon: 'key',
    ...over,
  });
const granola = (over: Partial<OnboardingStep> = {}) =>
  step('granola', 'Share your Granola notes with Wrapt', over);
const view = (steps: OnboardingStep[], canComplete = false): OnboardingView => ({
  state: 'pending',
  required: true,
  can_complete: canComplete,
  steps,
});

const meta = {
  title: 'Shell/Onboarding/Checklist',
  component: Checklist,
  parameters: { layout: 'fullscreen' },
  args: {
    onAction: fn(),
    onTick: fn(),
    onContinue: fn(),
    view: view([google(), acme(), granola()]),
  },
  decorators: [
    (Story) => (
      <AuthPage>
        <Story />
      </AuthPage>
    ),
  ],
} satisfies Meta<typeof Checklist>;
export default meta;

type Story = StoryObj<typeof meta>;

/** Nothing done: Acme waits for Google, Continue is off. */
export const ToDo: Story = {
  play: async () => {
    await expect(await screen.findByText('0 of 2 required steps done')).toBeVisible();
    await expect(screen.getByRole('button', { name: 'Continue to Wrapt' })).toBeDisabled();
  },
};

/** Google connected: the Acme key is next. */
export const GoogleConnected: Story = {
  args: {
    view: view([google({ status: 'connected', account: 'priya.rao@wrapt.example' }), acme()]),
  },
};

/** Google's access was refused: the reason shows under the step. */
export const GoogleDenied: Story = {
  args: { errors: { google: 'Access was not granted.' } },
};

/** The saved Google access stopped working. */
export const NeedsReconnect: Story = {
  args: {
    view: view([
      google({ status: 'needs_reconnect', connection_id: 'c-1', reason: 'scope_missing' }),
      acme(),
      granola(),
    ]),
  },
};

/** A development stack without Google: the Acme key is not blocked. */
export const GoogleNotAvailable: Story = {
  args: {
    view: view([google({ status: 'unavailable', required: false }), acme(), granola()]),
  },
};

/** Everything required is done: Continue is on. */
export const Ready: Story = {
  args: {
    view: view(
      [
        google({ status: 'connected', account: 'priya.rao@wrapt.example' }),
        acme({ status: 'connected', account: 'Acme · Priya Rao' }),
        granola({ status: 'done' }),
      ],
      true,
    ),
  },
  play: async () => {
    await expect(await screen.findByRole('button', { name: 'Continue to Wrapt' })).toBeEnabled();
  },
};

/** Continue was refused: a step changed since the last read. */
export const Missing: Story = {
  args: { missing: ['google', 'acme'] },
};
