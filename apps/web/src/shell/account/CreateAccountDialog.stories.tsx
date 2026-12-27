import type { Meta, StoryObj } from '@storybook/react-vite';
import { expect, fn, screen, userEvent, within } from 'storybook/test';
import { answer, createStoryApi, problem, withQueries } from '@/shell/states/story-support';
import type { StoryRoutes } from '@/shell/states/story-support';
import { createFixtureServices } from '@/test/fixtures/services';
import { withShell } from '@/test/with-shell';
import { CreateAccountDialog } from './CreateAccountDialog';

const meta = {
  title: 'Shell/Account/Create account dialog',
  component: CreateAccountDialog,
  parameters: { layout: 'fullscreen' },
  args: { open: true, onOpenChange: fn(), onCreated: fn() },
} satisfies Meta<typeof CreateAccountDialog>;
export default meta;

type Story = StoryObj<typeof meta>;

const servicesWith = (routes: StoryRoutes) =>
  createFixtureServices({
    role: 'admin',
    api: createStoryApi({
      'POST /api/v1/me/account:create': () => answer(undefined, 204),
      'GET /api/v1/bootstrap': () => problem(500, 'internal'),
      ...routes,
    }),
  });

const decorators = (services: ReturnType<typeof servicesWith>) => [
  withQueries(services),
  withShell({ services, url: '/settings/account' }),
];

const validation = (errors: { pointer: string; code: string }[]) => ({
  error: {
    type: 'https://wrapt.example/problems/validation_failed',
    title: 'Invalid account',
    status: 422,
    code: 'validation_failed',
    errors,
  },
  response: new Response(null, { status: 422 }),
});

async function fillIn(email: string, password: string) {
  const dialog = await screen.findByRole('dialog', { name: 'Create your account' });
  await userEvent.type(within(dialog).getByLabelText('Your name'), 'Maya Lind');
  await userEvent.type(within(dialog).getByLabelText('Email'), email);
  await userEvent.type(within(dialog).getByLabelText('Password'), password);
  await userEvent.click(within(dialog).getByRole('button', { name: 'Create account' }));
  return dialog;
}

const plain = servicesWith({});

/** Mockup `MODALS['create-account']`: name, email, password, Cancel and Create account. */
export const Default: Story = {
  decorators: decorators(plain),
  play: async () => {
    const dialog = await screen.findByRole('dialog', { name: 'Create your account' });
    await expect(
      within(dialog).getByText(/Add people or move Wrapt to a server: first create your account/),
    ).toBeVisible();
    await expect(within(dialog).getByLabelText('Your name')).toBeVisible();
    await expect(within(dialog).getByLabelText('Email')).toBeVisible();
    await expect(within(dialog).getByLabelText('Password')).toBeVisible();
    await expect(within(dialog).getByRole('button', { name: 'Create account' })).toBeDisabled();
  },
};

const rejected = servicesWith({
  'POST /api/v1/me/account:create': () =>
    validation([{ pointer: '/password', code: 'password_too_common' }]),
});

/** The server's password policy, under the password field. */
export const ValidationError: Story = {
  decorators: decorators(rejected),
  play: async () => {
    const dialog = await fillIn('maya.lind@wrapt.example', 'passwordpassword');
    await expect(
      await within(dialog).findByText('That password is too common. Choose another.'),
    ).toBeVisible();
  },
};

const taken = servicesWith({
  'POST /api/v1/me/account:create': () => ({
    error: {
      type: 'https://wrapt.example/problems/conflict',
      title: 'conflict',
      status: 409,
      code: 'conflict',
      errors: [
        { pointer: '/email', code: 'email_unavailable', message: 'this address is already in use' },
      ],
    },
    response: new Response(null, { status: 409 }),
  }),
});

/** Another person has this address. */
export const EmailTaken: Story = {
  decorators: decorators(taken),
  play: async () => {
    const dialog = await fillIn('tom@wrapt.example', 'a-much-longer-passphrase');
    await expect(
      await within(dialog).findByText('That address is already in use. Use another one.'),
    ).toBeVisible();
  },
};

const stale = servicesWith({
  'POST /api/v1/me/account:create': () => problem(403, 'step_up_required'),
});

/** A stale session shows the shared prompt; a `local` session confirms with one click. */
export const StepUp: Story = {
  decorators: decorators(stale),
  play: async () => {
    const dialog = await fillIn('maya.lind@wrapt.example', 'a-much-longer-passphrase');
    await expect(await within(dialog).findByText("Confirm it's you")).toBeVisible();
  },
};
