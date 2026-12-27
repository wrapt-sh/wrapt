import type { Meta, StoryObj } from '@storybook/react-vite';
import { expect, screen } from 'storybook/test';
import { createStubApi } from '@/data/api';
import { Shell } from '../look/Shell';
import { acknowledgeFolders, blankPlan, blankSecrets, withUse, type SetupPlan } from '../plan/plan';
import type { SetupResult, SetupRun } from './run-setup-plan';
import { SettingUp } from './SettingUp';

interface Args {
  plan: SetupPlan;
  run: (run: SetupRun) => Promise<SetupResult>;
}

const solo = acknowledgeFolders(withUse(blankPlan(), 'solo'));
const team: SetupPlan = {
  ...withUse(blankPlan(), 'team'),
  payer: 'pooled_seats',
  payerAccepted: true,
  invites: ['lena.brandt@wrapt.example', 'omar.said@wrapt.example'],
};
const forever = () => new Promise<never>(() => undefined);

/** "Setting up Wrapt on …": the list, with the work faked. */
const meta = {
  title: 'Shell/Setup/SettingUp',
  parameters: { layout: 'fullscreen' },
  render: ({ plan, run }: Args) => (
    <Shell screen="setup" progress={0.6}>
      <SettingUp
        api={createStubApi()}
        plan={plan}
        secrets={blankSecrets()}
        where={plan.use === 'solo' ? 'this Mac' : 'this server'}
        onContinue={() => undefined}
        go={() => undefined}
        run={run}
      />
    </Shell>
  ),
} satisfies Meta<Args>;
export default meta;

type Story = StoryObj<typeof meta>;

export const Running: Story = {
  args: {
    plan: solo,
    run: async ({ report }) => {
      await report({ id: 'account', state: 'done' });
      await report({ id: 'agents', state: 'running' });
      return forever();
    },
  },
  play: async () => {
    await expect(
      await screen.findByRole('heading', { name: 'Setting up Wrapt on this Mac' }),
    ).toBeVisible();
  },
};

export const Failed: Story = {
  args: {
    plan: solo,
    run: async ({ report }) => {
      await report({ id: 'account', state: 'done' });
      await report({
        id: 'agents',
        state: 'failed',
        failure: { reason: 'Git was not found on this Mac.', ask: 'none' },
      });
      return forever();
    },
  },
  play: async () => {
    await expect(await screen.findByRole('alert')).toBeVisible();
    await expect(screen.getByRole('button', { name: 'Continue without it' })).toBeVisible();
  },
};

/** Done, with the invite links that are shown only here. */
export const Links: Story = {
  args: {
    plan: team,
    run: async ({ report }) => {
      await report({ id: 'account', state: 'done' });
      await report({ id: 'payer', state: 'done' });
      await report({ id: 'invites', state: 'done' });
      await report({ id: 'finish', state: 'done' });
      return {
        invites: team.invites.map((email, i) => ({
          email,
          outcome: 'invited' as const,
          link: `https://wrapt.example/invite#example-${String(i + 1)}`,
        })),
        invitedBefore: [],
      };
    },
  },
  play: async () => {
    await expect(await screen.findByRole('region', { name: 'Invite links' })).toBeVisible();
  },
};
