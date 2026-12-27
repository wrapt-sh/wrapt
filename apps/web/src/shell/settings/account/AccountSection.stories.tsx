import type { Meta, StoryObj } from '@storybook/react-vite';
import { expect, screen, userEvent, waitFor, within } from 'storybook/test';
import {
  answer,
  createStoryApi,
  problem,
  withQueries,
  type StoryRoutes,
} from '@/shell/states/story-support';
import { instanceView } from '@/shell/setup/fixtures';
import { createFixtureServices } from '@/test/fixtures/services';
import { withShell } from '@/test/with-shell';
import type { PasswordStatus, SignInMethods } from './api';
import { AccountSection } from './AccountSection';

const meta = {
  title: 'Shell/Settings/My account',
  component: AccountSection,
  parameters: { layout: 'padded' },
} satisfies Meta<typeof AccountSection>;
export default meta;

type Story = StoryObj<typeof meta>;

const google = {
  id: 'google',
  provider_name: 'Google',
  preset: 'google',
  linked_at: '2026-09-02T10:00:00Z',
  last_login_at: '2026-10-20T08:15:00Z',
} as const;

const acme = {
  id: '0195f000-0000-7000-8004-000000000001',
  provider_name: 'Acme SSO',
  preset: null,
  linked_at: '2026-10-04T10:00:00Z',
  last_login_at: '2026-10-19T17:42:00Z',
} as const;

function servicesFor(password: PasswordStatus, methods: SignInMethods, writes: StoryRoutes = {}) {
  return createFixtureServices({
    role: 'member',
    api: createStoryApi({
      'GET /api/v1/me/password': () => answer(password),
      'GET /api/v1/me/sign-in-methods': () => answer(methods),
      ...writes,
    }),
  });
}

const set: PasswordStatus = { set: true, changed_at: '2026-10-01T09:00:00Z' };
const methods: SignInMethods = {
  password: { enabled: true, set: true, changed_at: '2026-10-01T09:00:00Z' },
  identities: [google],
  linkable: [{ slug: 'acme-sso', display_name: 'Acme SSO', preset: null }],
};

const usual = servicesFor(set, methods);

/** The password card with its hint, the methods by provider name, and a provider to link. */
export const Default: Story = {
  decorators: [withQueries(usual), withShell({ services: usual, url: '/settings/account' })],
  play: async ({ canvasElement }) => {
    const view = within(canvasElement);
    await expect(await view.findByLabelText('Current password')).toBeVisible();
    await expect(view.getByRole('button', { name: 'Unlink Google' })).toBeVisible();
    await expect(view.getByRole('button', { name: 'Link Acme SSO' })).toBeVisible();
    await userEvent.type(view.getByLabelText('New password'), 'short');
    await expect(view.getByText('Too short: use at least 12 characters')).toBeVisible();
  },
};

const first = servicesFor(
  { set: false, changed_at: null },
  {
    password: { enabled: true, set: false, changed_at: null },
    identities: [google, acme],
    linkable: [],
  },
);

/** No password yet: "Set a password" has no current-password field. */
export const SetAPassword: Story = {
  decorators: [withQueries(first), withShell({ services: first, url: '/settings/account' })],
  play: async ({ canvasElement }) => {
    const view = within(canvasElement);
    await expect(await view.findByRole('heading', { name: 'Set a password' })).toBeVisible();
    await expect(view.queryByLabelText('Current password')).toBeNull();
    await expect(view.getByText('Every available provider is linked.')).toBeVisible();
  },
};

/** Back from the provider's consent screen. */
export const JustLinked: Story = {
  decorators: [
    withQueries(usual),
    withShell({ services: usual, url: '/settings/account?linked=1' }),
  ],
  play: async ({ canvasElement }) => {
    await expect(await within(canvasElement).findByText(/Sign-in method linked/)).toBeVisible();
  },
};

/** Unlink asks first. */
export const ConfirmUnlink: Story = {
  decorators: [withQueries(usual), withShell({ services: usual, url: '/settings/account' })],
  play: async ({ canvasElement }) => {
    const view = within(canvasElement);
    await userEvent.click(await view.findByRole('button', { name: 'Unlink Google' }));
    await expect(
      view.getByText('Unlink Google? You will no longer sign in with it.'),
    ).toBeVisible();
  },
};

const stale = servicesFor(set, methods, {
  'POST /api/v1/me/password:change': () => problem(403, 'step_up_required'),
});

/** A change that needs a recent sign-in shows the shared prompt. */
export const StepUp: Story = {
  decorators: [withQueries(stale), withShell({ services: stale, url: '/settings/account' })],
  play: async ({ canvasElement }) => {
    const view = within(canvasElement);
    await userEvent.type(await view.findByLabelText('Current password'), 'correct-horse-battery');
    await userEvent.type(view.getByLabelText('New password'), 'a-much-longer-passphrase');
    await userEvent.click(view.getByRole('button', { name: 'Change password' }));
    await expect(await view.findByText("Confirm it's you")).toBeVisible();
  },
};

const failing = createFixtureServices({
  role: 'member',
  api: createStoryApi({
    'GET /api/v1/me/password': () => problem(500, 'internal'),
    'GET /api/v1/me/sign-in-methods': () => problem(500, 'internal'),
  }),
});

export const LoadFailed: Story = {
  decorators: [withQueries(failing), withShell({ services: failing, url: '/settings/account' })],
  play: async ({ canvasElement }) => {
    const view = within(canvasElement);
    await expect(await view.findByText("Couldn't load your password settings")).toBeVisible();
    await expect(await view.findByText("Couldn't load your sign-in methods")).toBeVisible();
  },
};

const local = createFixtureServices({
  role: 'admin',
  api: createStoryApi({
    'GET /api/v1/admin/instance': () => answer(instanceView({ local_mode: true })),
    'GET /api/v1/me/password': () => answer({ set: false, changed_at: null }),
    'GET /api/v1/me/sign-in-methods': () =>
      answer<SignInMethods>({
        password: { enabled: false, set: false, changed_at: null },
        identities: [],
        linkable: [],
      }),
  }),
});

/** Local mode (no account yet): the "Create your account" card tops the page (OV1b plan D8). */
export const LocalMode: Story = {
  decorators: [withQueries(local), withShell({ services: local, url: '/settings/account' })],
  play: async ({ canvasElement }) => {
    const view = within(canvasElement);
    const card = await view.findByRole('region', { name: 'Create your account' });
    await expect(within(card).getByText('This Wrapt has no account yet')).toBeVisible();
    await userEvent.click(within(card).getByRole('button', { name: 'Create your account' }));
    const dialog = await screen.findByRole('dialog', { name: 'Create your account' });
    // The dialog fades in: wait until it is shown instead of asserting its first frame.
    await waitFor(() => expect(within(dialog).getByLabelText('Your name')).toBeVisible());
  },
};
