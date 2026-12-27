import type { Meta, StoryObj } from '@storybook/react-vite';
import { expect, screen, userEvent, waitFor } from 'storybook/test';
import { createFakeLocation } from '@/boot/location';
import { fakeLocalServer, type FakeServerOptions } from '../local/test-server';
import { SetupEntryPage } from './SetupEntryPage';

interface Args {
  options?: FakeServerOptions;
  /** The address the page is opened at; a public one by default. */
  url?: string;
}

/** The questions of a new Wrapt (ADR-0130), over the fake server of the tests. */
const meta = {
  title: 'Shell/Setup/SetupEntryPage',
  parameters: { layout: 'fullscreen' },
  render: ({ options = {}, url = 'https://wrapt.example/setup' }: Args) => {
    // A story does not go on with the answers of the one before it.
    window.sessionStorage.clear();
    return (
      <SetupEntryPage
        api={fakeLocalServer(options).api}
        location={createFakeLocation(url)}
        replaceUrl={() => undefined}
      />
    );
  },
} satisfies Meta<Args>;
export default meta;

type Story = StoryObj<typeof meta>;

const here: Args = {
  url: 'http://127.0.0.1:8080/setup?path=new',
  options: { authOptions: { local: true } },
};
const server: Args = { url: 'https://wrapt.example/setup?path=new' };

const title = async (name: string) => {
  await expect(await screen.findByRole('heading', { level: 1, name })).toBeVisible();
};
const press = async (name: string | RegExp) =>
  userEvent.click(await screen.findByRole('button', { name }));
const choose = async (name: RegExp) => userEvent.click(await screen.findByRole('radio', { name }));

async function toAi(use: RegExp) {
  await choose(use);
  await press('Continue');
  await title('What should Wrapt include?');
  await press(/^Continue/);
  await title('Connect your AI accounts');
}

async function toPeople() {
  await toAi(/My team/);
  await choose(/Pooled seats/);
  await userEvent.click(screen.getByRole('checkbox'));
  await press('Continue');
  await title('Create your account');
  await userEvent.type(screen.getByLabelText('Your name'), 'Maya Lind');
  await userEvent.type(screen.getByLabelText('Email'), 'maya.lind@wrapt.example');
  await userEvent.type(screen.getByLabelText('Password'), ['fictional', 'password'].join('-'));
  await userEvent.type(screen.getByLabelText('Team name'), 'Example Co');
  await press('Continue');
  await title('Sign-in and people');
}

/** The first screen, on the computer Wrapt runs on. */
export const Start: Story = {
  args: { ...here, url: 'http://127.0.0.1:8080/setup' },
  play: async () => {
    await title('Welcome to Wrapt');
    await choose(/Set up a new Wrapt/);
  },
};

/** The invite link or the team's address, with this Wrapt's own address refused. */
export const Join: Story = {
  args: { url: 'https://wrapt.example/setup' },
  play: async () => {
    await choose(/Join your team/);
    await press('Continue');
    await userEvent.type(
      await screen.findByLabelText('Invite link or address'),
      'https://wrapt.example',
    );
    await press('Join');
    await expect(await screen.findByText(/This is the new Wrapt/)).toBeVisible();
  },
};

/** Another browser than the one on this computer, and a wrong code. */
export const Code: Story = {
  args: { ...server, options: { setupSession: 'expired' } },
  play: async () => {
    await title('Enter the setup code');
    await userEvent.type(screen.getByRole('textbox', { name: 'Setup code' }), 'wsetup_wrong');
    await press('Continue');
    await expect(await screen.findByText(/This code is not valid/)).toBeVisible();
  },
};

/** "Just me", with the sentence about agents in folders. */
export const Use: Story = {
  args: here,
  play: async () => {
    await choose(/Just me, on this/);
    await expect(await screen.findByText(/they can read and change/)).toBeVisible();
  },
};

/** "My team" on a Wrapt that answers only on this computer. */
export const Elsewhere: Story = {
  args: here,
  play: async () => {
    await choose(/My team/);
    await press('Continue');
    await title('Where Wrapt runs');
  },
};

/** On this computer, where some plugins need a public address. */
export const Plugins: Story = {
  args: here,
  play: async () => {
    await choose(/Just me, on this/);
    await press('Continue');
    await title('What should Wrapt include?');
    await choose(/Full/);
  },
};

/** The accounts and who pays for them, with a login of the wrong kind. */
export const AiAccounts: Story = {
  args: server,
  play: async () => {
    await toAi(/My team/);
    await choose(/Pooled seats/);
    await userEvent.type(screen.getByLabelText('Claude Code login'), 'not a token{Enter}');
    await expect(screen.getByLabelText('Claude Code login')).toHaveAttribute(
      'aria-invalid',
      'true',
    );
  },
};

/** How to get a key, over the accounts. */
export const Keys: Story = {
  args: server,
  play: async () => {
    await toAi(/always on/);
    await press('How to get a key');
    const dialog = await screen.findByRole('dialog');
    await waitFor(() => expect(dialog).toBeVisible());
  },
};

/** The account, sent empty. */
export const Account: Story = {
  args: server,
  play: async () => {
    await toAi(/always on/);
    await press('Skip for now');
    await title('Create your account');
    await press('Continue');
    await expect(await screen.findByText('Type your name.')).toBeVisible();
  },
};

export const People: Story = { args: server, play: toPeople };

export const Review: Story = {
  args: server,
  play: async () => {
    await toPeople();
    await press('Continue');
    await title('Ready to set up');
  },
};
