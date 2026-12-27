import type { Meta, StoryObj } from '@storybook/react-vite';
import { expect, within } from 'storybook/test';
import { withNotesWorld } from '@/test/notes/story-world';
import { Backlinks } from './Backlinks';

/* `Backlinks` as the Task screen shows it (the rail's Links, rows variant), over the mock world
 * (fictional data): the pattern other modules copy. The story renders the real Task route; the
 * args document the props the screen passes. The grouped variant, with several kinds, is covered
 * by `Backlinks.test.tsx`. */

const meta = {
  title: 'Shell/Backlinks',
  component: Backlinks,
  parameters: { layout: 'fullscreen' },
  args: {
    subject: 'T-1',
    kinds: ['mentions', 'attached'],
    title: 'Linked',
    emptyText: '',
    variant: 'rows',
  },
} satisfies Meta<typeof Backlinks>;
export default meta;

type Story = StoryObj<typeof meta>;

/** A task with a page attached to it and a page that mentions it. */
export const Rows: Story = {
  decorators: [withNotesWorld('/tasks/T-1')],
  play: async () => {
    const body = within(document.body);
    await expect(await body.findByText('Note · N-4')).toBeVisible();
    await expect(
      within(body.getByRole('region', { name: 'Linked' })).getAllByRole('link'),
    ).toHaveLength(2);
  },
};
