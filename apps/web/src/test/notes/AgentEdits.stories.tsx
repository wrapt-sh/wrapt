import type { Meta, StoryObj } from '@storybook/react-vite';
import { expect, userEvent, waitFor, within } from 'storybook/test';
import { mockNotes } from '@/mocks/notes';
import { withNotesWorld } from './story-world';

/* The Agent edits tab of a page, over the mock Notes world (fictional data). */

const meta = {
  title: 'Notes/Agent edits',
  parameters: { layout: 'fullscreen' },
} satisfies Meta;
export default meta;

type Story = StoryObj<typeof meta>;

const body = () => within(document.body);

async function openTab() {
  await userEvent.click(await body().findByRole('button', { name: 'Page menu' }));
  await userEvent.click(await body().findByRole('menuitem', { name: 'Agent edits' }));
  // The menu fades out; an accessibility check must not see it mid-fade.
  await waitFor(() => expect(body().queryByRole('menu')).toBeNull());
}

/** An agent's proposal waits for a decision, with its diff. */
export const Proposed: Story = {
  decorators: [withNotesWorld('/notes/N-4')],
  play: async () => {
    await openTab();
    const proposed = await body().findByRole('region', { name: 'Proposed edits' });
    const row = await within(proposed).findByRole('article', { name: 'Proposal PC-12' });
    await expect(await within(row).findByRole('region', { name: 'Change' })).toBeVisible();
    await expect(within(row).getByRole('button', { name: 'Approve' })).toBeEnabled();
  },
};

/** A revert that finds blocks changed since the edit keeps them and lists them. */
export const AppliedWithConflicts: Story = {
  decorators: [
    withNotesWorld('/notes/N-4', {
      setup: () => {
        mockNotes.revertConflict = true;
      },
    }),
  ],
  play: async () => {
    await openTab();
    const applied = await body().findByRole('region', { name: 'Applied edits' });
    const row = await within(applied).findByRole('article', { name: /TH-1/ });
    await userEvent.click(within(row).getByRole('button', { name: 'Revert this edit' }));
    await waitFor(async () => {
      await expect(within(row).getByText(/Changed since the edit; kept as is/)).toBeVisible();
    });
  },
};
