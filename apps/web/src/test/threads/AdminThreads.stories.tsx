import type { Meta, StoryObj } from '@storybook/react-vite';
import { expect, userEvent, within } from 'storybook/test';
import { mockThreads } from '@/mocks/threads';
import { withThreadsWorld } from './story-world';

/*
 * The three Admin sections Threads contributes (D11): Threads (defaults), Skills and Account
 * pool, over the mock Threads world (fictional data). Light and dark run through the same
 * stories, with axe.
 */

const meta = {
  title: 'Threads/Admin',
  parameters: { layout: 'fullscreen' },
} satisfies Meta;
export default meta;

type Story = StoryObj<typeof meta>;

const body = () => within(document.body);

/** The defaults for new threads. */
export const Settings: Story = {
  decorators: [withThreadsWorld('/admin/threads.settings')],
  play: async () => {
    await expect(await body().findByRole('group', { name: 'Default agent' })).toBeVisible();
    await expect(body().getByRole('combobox', { name: 'Default machine' })).toBeVisible();
  },
};

/** The pool: counts, the waiting banner, last checked, an account without a credential. */
export const Pool: Story = {
  decorators: [
    withThreadsWorld('/admin/threads.pool', {
      setup: () => {
        // No acceptance recorded yet, so the waiting banner shows.
        mockThreads.acceptances.length = 0;
        for (const b of mockThreads.buckets.values())
          if (b.label === 'claude-pool-04') {
            b.credential = null;
            b.status = 'disabled';
          }
      },
    }),
  ],
  play: async () => {
    await expect(await body().findByRole('button', { name: 'Add account' })).toBeVisible();
    await expect(await body().findByText('No credential')).toBeVisible();
    await expect(await body().findByText(/waiting for shared-login acceptance/)).toBeVisible();
    await expect(body().queryByText('How accounts are shared')).toBeNull();
  },
};

/** An unhealthy account keeps its error inline. */
export const PoolUnhealthy: Story = {
  decorators: [
    withThreadsWorld('/admin/threads.pool', {
      setup: () => {
        for (const b of mockThreads.buckets.values())
          if (b.label === 'claude-pool-03') {
            b.status = 'unhealthy';
            b.last_error = 'The provider refused the token (401).';
          }
      },
    }),
  ],
  play: async () => {
    await expect(await body().findByText('The provider refused the token (401).')).toBeVisible();
  },
};

/** Remove asks first. */
export const PoolRemove: Story = {
  decorators: [withThreadsWorld('/admin/threads.pool')],
  play: async () => {
    await userEvent.click(
      await body().findByRole('button', { name: 'Actions for claude-pool-04' }),
    );
    await userEvent.click(await body().findByRole('menuitem', { name: 'Remove' }));
    await expect(
      await body().findByText('Remove claude-pool-04? Threads stop using it; its history stays.'),
    ).toBeVisible();
  },
};

/** The skills library: library skills first, then the built-ins with their lock tag (ADR-0094). */
export const Skills: Story = {
  decorators: [withThreadsWorld('/admin/threads.skills')],
  play: async () => {
    await expect(await body().findByText('release-notes')).toBeVisible();
    await expect(body().getByText('wrapt-context')).toBeVisible();
    await expect(body().getByRole('button', { name: 'New skill' })).toBeVisible();
  },
};

/** A library skill's drawer: the rendered SKILL.md, the files and the version history. */
export const SkillDrawer: Story = {
  decorators: [withThreadsWorld('/admin/threads.skills')],
  play: async () => {
    await userEvent.click(await body().findByRole('row', { name: 'Open release-notes' }));
    const drawer = within(await body().findByRole('dialog', { name: 'release-notes' }));
    await expect(await drawer.findByRole('heading', { name: 'Release notes' })).toBeVisible();
    await expect(await drawer.findByRole('button', { name: 'Restore v1' })).toBeVisible();
  },
};

/** A built-in skill's drawer: read-only, with the lock note. */
export const SkillDrawerBuiltIn: Story = {
  decorators: [withThreadsWorld('/admin/threads.skills')],
  play: async () => {
    await userEvent.click(await body().findByRole('row', { name: 'Open wrapt-context' }));
    await expect(
      await body().findByText(/Built-in skills ship with the thread image/),
    ).toBeVisible();
  },
};

/** The editor over a skill: description and instructions apart, the files, a change note. */
export const SkillEditor: Story = {
  decorators: [withThreadsWorld('/admin/threads.skills')],
  play: async () => {
    await userEvent.click(await body().findByRole('row', { name: 'Open release-notes' }));
    await userEvent.click(await body().findByRole('button', { name: 'Edit' }));
    const dialog = within(await body().findByRole('dialog', { name: 'Edit release-notes' }));
    await expect(dialog.getByLabelText('Name')).toHaveValue('release-notes');
    await expect(dialog.getByRole('button', { name: 'Import folder' })).toBeVisible();
  },
};

/** The New skill dialog: both imports are offered. */
export const SkillNew: Story = {
  decorators: [withThreadsWorld('/admin/threads.skills')],
  play: async () => {
    await userEvent.click(await body().findByRole('button', { name: 'New skill' }));
    const dialog = within(await body().findByRole('dialog', { name: 'New skill' }));
    await expect(dialog.getByRole('button', { name: 'Import zip' })).toBeVisible();
  },
};

/** The delete confirmation names the projects that lose the skill. */
export const SkillDelete: Story = {
  decorators: [withThreadsWorld('/admin/threads.skills')],
  play: async () => {
    await userEvent.click(await body().findByRole('row', { name: 'Open release-notes' }));
    await userEvent.click(await body().findByRole('button', { name: 'Delete' }));
    await expect(await body().findByText(/Used by Default/)).toBeVisible();
  },
};
