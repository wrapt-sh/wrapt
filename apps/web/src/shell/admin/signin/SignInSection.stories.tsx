import type { FetchResultLike } from '@wrapt/api-client/query';
import type { Meta, StoryObj } from '@storybook/react-vite';
import { expect, screen, userEvent, waitFor, within } from 'storybook/test';
import { initialSignupRequests } from '@/mocks/account-admin-fixtures';
import { initialAdminUsers } from '@/mocks/fixtures';
import { providerView, signupPolicy } from '@/shell/setup/fixtures';
import {
  answer,
  createStoryApi,
  problem,
  withQueries,
  type StoryRoutes,
} from '@/shell/states/story-support';
import { createFixtureServices } from '@/test/fixtures/services';
import { withShell } from '@/test/with-shell';
import { SignInSection } from './SignInSection';

const meta = {
  title: 'Shell/Admin/Sign-in',
  component: SignInSection,
  parameters: { layout: 'padded' },
} satisfies Meta<typeof SignInSection>;
export default meta;

type Story = StoryObj<typeof meta>;

const providers = (extra: StoryRoutes = {}): StoryRoutes => ({
  'GET /api/v1/admin/auth-providers': () =>
    answer({
      items: [
        providerView('password', { display_order: 1, enabled: true }),
        providerView('google', { display_order: 2, enabled: true, credential_source: 'config' }),
        providerView('acme-sso', {
          display_name: 'Acme SSO',
          display_order: 3,
          credential_source: 'database',
          has_secret: false,
          issuer_url: 'https://sso.acme.example',
        }),
      ],
    }),
  'GET /api/v1/admin/signup': () => answer(signupPolicy()),
  'GET /api/v1/admin/signup-requests': (options) =>
    // Each status is its own list: only the waiting list has rows, so each address shows once.
    answer({
      items:
        options?.query?.status === 'pending'
          ? initialSignupRequests().filter((r) => r.status === 'pending')
          : [],
      next_cursor: null,
    }),
  'GET /api/v1/admin/users': () => answer({ items: initialAdminUsers(), next_cursor: null }),
  ...extra,
});

const servicesFor = (routes: StoryRoutes) =>
  createFixtureServices({ role: 'admin', api: createStoryApi(routes) });

const usual = servicesFor(providers());

/** The providers table, the sign-up card and the requests queue. */
export const Default: Story = {
  decorators: [withQueries(usual), withShell({ services: usual, url: '/admin/signin' })],
  play: async ({ canvasElement }) => {
    const view = within(canvasElement);
    await expect(await view.findByRole('table', { name: 'Providers' })).toBeVisible();
    await expect(view.getByRole('switch', { name: 'Disable Google' })).toBeVisible();
    await expect(view.getByRole('button', { name: 'Invite only' })).toHaveAttribute(
      'aria-pressed',
      'true',
    );
    await expect(await view.findByText('jonas.weber@wrapt.example')).toBeVisible();
  },
};

/** Add provider: Generic OIDC, or the Google preset prefilled. */
export const AddProvider: Story = {
  decorators: [withQueries(usual), withShell({ services: usual, url: '/admin/signin' })],
  play: async ({ canvasElement }) => {
    await userEvent.click(
      await within(canvasElement).findByRole('button', { name: 'Add provider' }),
    );
    const drawer = await screen.findByRole('dialog', { name: 'Add a sign-in provider' });
    await userEvent.click(within(drawer).getByRole('button', { name: 'Google preset' }));
    await waitFor(async () => {
      await expect(within(drawer).getByLabelText('Issuer URL')).toHaveValue(
        'https://accounts.google.com',
      );
    });
  },
};

const lastWayIn = (): FetchResultLike<never> => ({
  error: {
    type: 'https://wrapt.example/problems/conflict',
    title: 'conflict',
    status: 409,
    code: 'conflict',
    reason: 'last_sign_in_method_instance',
  },
  response: new Response(null, { status: 409 }),
});

const refused = servicesFor(
  providers({ 'POST /api/v1/admin/auth-providers/{id}:disable': lastWayIn }),
);

/** Turning off the last way in is refused, and the page says why. */
export const DisableRefused: Story = {
  decorators: [withQueries(refused), withShell({ services: refused, url: '/admin/signin' })],
  play: async ({ canvasElement }) => {
    const view = within(canvasElement);
    await userEvent.click(await view.findByRole('switch', { name: 'Disable Google' }));
    await expect(await view.findByText('Google stays on.')).toBeVisible();
  },
};

const stepUp = servicesFor(
  providers({ 'PATCH /api/v1/admin/signup': () => problem(403, 'step_up_required') }),
);

/** A change that needs a recent sign-in shows the shared prompt. */
export const StepUpRequired: Story = {
  decorators: [withQueries(stepUp), withShell({ services: stepUp, url: '/admin/signin' })],
  play: async ({ canvasElement }) => {
    const view = within(canvasElement);
    await userEvent.click(await view.findByRole('button', { name: 'Closed' }));
    await userEvent.click(view.getByRole('button', { name: 'Save sign-up' }));
    await expect(await view.findByText("Confirm it's you")).toBeVisible();
  },
};

const quiet = servicesFor(
  providers({
    'GET /api/v1/admin/signup-requests': () => answer({ items: [], next_cursor: null }),
  }),
);

/** Nobody has asked to join. */
export const NoRequests: Story = {
  decorators: [withQueries(quiet), withShell({ services: quiet, url: '/admin/signin' })],
  play: async ({ canvasElement }) => {
    await expect(
      await within(canvasElement).findByText('No one has asked for access.'),
    ).toBeVisible();
  },
};

const hidden = servicesFor(
  providers({ 'GET /api/v1/admin/signup-requests': () => problem(404, 'not_found') }),
);

/** The queue is hidden from a person who may not see it. */
export const RequestsNotAvailable: Story = {
  decorators: [withQueries(hidden), withShell({ services: hidden, url: '/admin/signin' })],
  play: async ({ canvasElement }) => {
    await expect(await within(canvasElement).findByText('Not available')).toBeVisible();
  },
};

const ids = ['discovery', 'issuer', 'endpoints', 'jwks'] as const;
const tested = (failAt: number): StoryRoutes =>
  providers({
    'POST /api/v1/admin/auth-providers:test': () =>
      answer({
        ok: failAt < 0,
        issuer_url: 'https://sso.acme.example',
        redirect_uri: 'https://wrapt.example/auth/oidc/acme-sso/callback',
        checks: ids.map((id, i) =>
          failAt < 0 || i < failAt
            ? { id, status: 'pass' }
            : i === failAt
              ? { id, status: 'fail', code: 'issuer_mismatch' }
              : { id, status: 'skipped' },
        ),
      }),
  });

const passing = servicesFor(tested(-1));

/** Test on a row opens the drawer with every check passed and the redirect URI to copy. */
export const TestPassed: Story = {
  decorators: [withQueries(passing), withShell({ services: passing, url: '/admin/signin' })],
  play: async ({ canvasElement }) => {
    await userEvent.click(
      await within(canvasElement).findByRole('button', { name: 'Test Acme SSO' }),
    );
    const drawer = await screen.findByRole('dialog', { name: 'Acme SSO' });
    await expect(await within(drawer).findByText('All checks passed')).toBeVisible();
    await expect(within(drawer).getByRole('button', { name: 'Copy' })).toBeVisible();
  },
};

const failing = servicesFor(tested(1));

/** A failed check says why in plain words; the checks after it were not run. */
export const TestFailed: Story = {
  decorators: [withQueries(failing), withShell({ services: failing, url: '/admin/signin' })],
  play: async ({ canvasElement }) => {
    await userEvent.click(
      await within(canvasElement).findByRole('button', { name: 'Test Acme SSO' }),
    );
    const drawer = await screen.findByRole('dialog', { name: 'Acme SSO' });
    await expect(await within(drawer).findByText('A check failed')).toBeVisible();
    await expect(
      within(drawer).getByText('The document names a different issuer than the one configured.'),
    ).toBeVisible();
    await expect(within(drawer).getAllByText('Not run')).toHaveLength(2);
  },
};
