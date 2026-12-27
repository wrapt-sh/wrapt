import type { AdminUser, InviteList, InviteView, Page } from '@wrapt/api-client/platform';
import type { Meta, StoryObj } from '@storybook/react-vite';
import { expect, screen, userEvent, waitFor, within } from 'storybook/test';
import { initialAdminUsers } from '@/mocks/fixtures';
import { withOnboarding } from '@/mocks/onboarding';
import { initialInvites } from '@/mocks/onboarding-fixtures';
import { answer, createStoryApi, problem, withQueries } from '@/shell/states/story-support';
import { createFixtureServices } from '@/test/fixtures/services';
import { withShell } from '@/test/with-shell';
import { AdminLayout } from './AdminLayout';
import { invitesQuery, usersQuery } from './queries';
import { UsersSection } from './UsersSection';

const meta = {
  title: 'Shell/Admin/Users',
  component: UsersSection,
  parameters: { layout: 'padded' },
} satisfies Meta<typeof UsersSection>;
export default meta;

type Story = StoryObj<typeof meta>;

/** The mock's open invites as the list answers them: no token. */
const inviteList = (emailEnabled = true): InviteList => ({
  items: initialInvites().map((invite): InviteView => {
    const copy: Partial<typeof invite> = { ...invite };
    delete copy.token;
    return copy as InviteView;
  }),
  next_cursor: null,
  email_enabled: emailEnabled,
});

const seeded = (services: ReturnType<typeof createFixtureServices>) =>
  withQueries(services, (client) => {
    const page: Page<AdminUser> = {
      items: initialAdminUsers().map(withOnboarding),
      next_cursor: null,
    };
    client.setQueryData(usersQuery(services.api).queryKey, page);
    client.setQueryData(invitesQuery(services.api).queryKey, inviteList(true));
  });

/**
 * Picks an option and waits until the listbox has left the DOM: axe audits the whole document
 * after the story, and a listbox caught mid-close has lost the name it takes from the trigger.
 */
async function pickRole(canvasElement: HTMLElement, combobox: string, option: string) {
  await userEvent.click(await within(canvasElement).findByRole('combobox', { name: combobox }));
  await userEvent.click(await screen.findByRole('option', { name: option }));
  await waitFor(() => expect(screen.queryByRole('listbox')).toBeNull());
}

const services = createFixtureServices({ role: 'admin' });

export const List: Story = {
  decorators: [seeded(services), withShell({ services, url: '/admin/users' })],
  play: async ({ canvasElement }) => {
    const view = within(canvasElement);
    await expect(await view.findByText('tom@wrapt.example')).toBeVisible();
    await expect(view.getByRole('combobox', { name: 'Role of Tom Becker' })).toHaveTextContent(
      'Member',
    );
  },
};

/** The table with open invites: pending, expired, a person still onboarding, one needing attention. */
export const InvitesAndOnboarding: Story = {
  decorators: [seeded(services), withShell({ services, url: '/admin/users' })],
  play: async ({ canvasElement }) => {
    const view = within(canvasElement);
    await expect(await view.findByText('lena.brandt@wrapt.example')).toBeVisible();
    await expect(view.getByText('Link expired')).toBeVisible();
    await expect(view.getByText('Onboarding: step 1 of 2')).toBeVisible();
    await expect(view.getByText('Needs attention')).toBeVisible();
    await expect(view.getAllByRole('button', { name: 'Copy new link' })).toHaveLength(2);
    await expect(view.getAllByRole('button', { name: 'Revoke' })).toHaveLength(1);
  },
};

const inviteServices = createFixtureServices({
  role: 'admin',
  api: createStoryApi({
    'POST /api/v1/admin/invites': () =>
      answer({
        email_enabled: true,
        results: [
          {
            email: 'maya.ortiz@wrapt.example',
            outcome: 'invited',
            link: 'https://wrapt.example/invite#hrn_inv_example',
            email_status: 'sent',
          },
          { email: 'tom@wrapt.example', outcome: 'already_a_user' },
          { email: 'nobody@elsewhere.example', outcome: 'invalid_domain' },
        ],
      }),
  }),
});

/** The Invite people dialog: the form, then the result with a link and a pill per address. */
export const InviteDialogSteps: Story = {
  decorators: [
    seeded(inviteServices),
    withShell({ services: inviteServices, url: '/admin/users' }),
  ],
  play: async ({ canvasElement }) => {
    await userEvent.click(
      await within(canvasElement).findByRole('button', { name: 'Invite people' }),
    );
    const dialog = await screen.findByRole('dialog');
    // The dialog fades in: wait until it is opaque.
    await waitFor(async () => {
      await expect(
        within(dialog).getByText('Each person gets a single-use link that expires in 24 hours.'),
      ).toBeVisible();
    });
    await userEvent.click(within(dialog).getByLabelText('Email addresses'));
    await userEvent.paste('maya.ortiz@wrapt.example tom@wrapt.example nobody@elsewhere.example');
    await userEvent.click(within(dialog).getByRole('button', { name: 'Send invites' }));
    await expect(await within(dialog).findByText('1 of 3 invited')).toBeVisible();
    await expect(within(dialog).getByRole('button', { name: 'Copy link' })).toBeVisible();
    await expect(within(dialog).getByText('Not in a Workspace domain')).toBeVisible();
  },
};

const stepUpServices = createFixtureServices({
  role: 'admin',
  api: createStoryApi({ 'PATCH /api/v1/admin/users/{id}': () => problem(403, 'step_up_required') }),
});

/** A role change answered `step_up_required`: the prompt, and the row stays as it was. */
export const StepUpRequired: Story = {
  decorators: [
    seeded(stepUpServices),
    withShell({ services: stepUpServices, url: '/admin/users' }),
  ],
  play: async ({ canvasElement }) => {
    const view = within(canvasElement);
    await pickRole(canvasElement, 'Role of Tom Becker', 'Admin');
    await expect(await view.findByText("Confirm it's you")).toBeVisible();
    await expect(view.getByRole('combobox', { name: 'Role of Tom Becker' })).toHaveTextContent(
      'Member',
    );
  },
};

const conflictServices = createFixtureServices({
  role: 'admin',
  api: createStoryApi({ 'PATCH /api/v1/admin/users/{id}': () => problem(409, 'conflict') }),
});

/** The last admin cannot be demoted. */
export const LastAdmin: Story = {
  decorators: [
    seeded(conflictServices),
    withShell({ services: conflictServices, url: '/admin/users' }),
  ],
  play: async ({ canvasElement }) => {
    const view = within(canvasElement);
    await pickRole(canvasElement, 'Role of Maya Lind', 'Member');
    await expect(await view.findByRole('alert')).toHaveTextContent(/last admin/);
  },
};

const failing = createFixtureServices({
  role: 'admin',
  api: createStoryApi({ 'GET /api/v1/admin/users': () => problem(500, 'internal') }),
});

export const LoadFailed: Story = {
  decorators: [withQueries(failing), withShell({ services: failing, url: '/admin/users' })],
  play: async ({ canvasElement }) => {
    await expect(await within(canvasElement).findByText("Couldn't load users")).toBeVisible();
  },
};

const member = createFixtureServices({ role: 'member' });

/** A member or guest opening Admin sees the no-access state. */
export const NoAccess: Story = {
  render: () => <AdminLayout />,
  decorators: [withQueries(member), withShell({ services: member, url: '/admin' })],
  play: async ({ canvasElement }) => {
    await expect(
      await within(canvasElement).findByRole('heading', { name: 'Admin is for admins' }),
    ).toBeVisible();
  },
};
