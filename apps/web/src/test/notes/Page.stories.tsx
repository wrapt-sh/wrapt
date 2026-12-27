import type { Meta, StoryObj } from '@storybook/react-vite';
import { expect, waitFor, within } from 'storybook/test';
import { getCollabServer } from '@/mocks/collab';
import { seedMockComments } from '@/mocks/comments';
import { MOCK_USERS } from '@/mocks/fixtures';
import { seedMirrorNotes } from '@/mocks/notes';
import { mockNote, withNotesWorld } from './story-world';

/* The page screen over the mock Notes world (fictional data): the real route tree, the page body
 * on the collaboration test server. */

const meta = {
  title: 'Notes/Page',
  parameters: { layout: 'fullscreen' },
} satisfies Meta;
export default meta;

type Story = StoryObj<typeof meta>;

const body = () => within(document.body);

/** An editor of the space: the body is editable and settles on "Saved". */
export const Editable: Story = {
  decorators: [withNotesWorld('/notes/N-4')],
  play: async () => {
    const box = await body().findByRole('textbox', { name: 'Page body' });
    await waitFor(() => expect(box).toHaveAttribute('contenteditable', 'true'));
    await expect(await body().findByText('Saved')).toBeVisible();
  },
};

/** A viewer (Customer interview template is read-only for Maya): the body cannot be edited. */
export const ReadOnly: Story = {
  decorators: [withNotesWorld('/notes/N-11')],
  play: async () => {
    const box = await body().findByRole('textbox', { name: 'Page body' });
    await waitFor(() => expect(box).toHaveAttribute('contenteditable', 'false'));
  },
};

/** A page in the trash: the notice, no body. */
export const Trashed: Story = {
  decorators: [
    withNotesWorld('/notes/N-6', {
      setup: () => {
        mockNote('N-6').deletedAt = '2026-10-24T09:00:00Z';
      },
    }),
  ],
  play: async () => {
    // The notice itself: the sidebar's "Trash" link also says the word.
    await expect(await body().findByText(/may have been moved to the trash/)).toBeVisible();
    await expect(body().queryByRole('textbox', { name: 'Page body' })).toBeNull();
  },
};

/** The socket drops after the page settled: five seconds later the indicator says Offline. */
export const Offline: Story = {
  decorators: [withNotesWorld('/notes/N-4')],
  play: async () => {
    await expect(await body().findByText('Saved')).toBeVisible();
    getCollabServer().dropSocket(MOCK_USERS[0]?.user.id ?? '');
    await expect(
      await body().findByText('Offline — changes kept in this tab', undefined, { timeout: 9000 }),
    ).toBeVisible();
  },
};

/** The mockup's default page (N-14): icon-less title, attached chips and "2 backlinks". */
export const Mirror: Story = {
  decorators: [withNotesWorld('/notes/N-14', { setup: seedMirrorNotes })],
  play: async () => {
    await expect(await body().findByRole('textbox', { name: 'Page title' })).toHaveValue(
      'Wrapt: thread VMs and shared accounts',
    );
    await expect(await body().findByRole('button', { name: '2 backlinks' })).toBeVisible();
    await expect(await body().findByText('Attached to')).toBeVisible();
  },
};

/** An empty page: the title is empty with the placeholder "New page". */
export const Empty: Story = {
  decorators: [withNotesWorld('/notes/N-15', { setup: seedMirrorNotes })],
  play: async () => {
    const title = await body().findByRole('textbox', { name: 'Page title' });
    await expect(title).toHaveValue('');
    await expect(title).toHaveAttribute('placeholder', 'New page');
  },
};

/** A page with comments: they sit under the title, with no "Comments" heading. */
export const WithComments: Story = {
  decorators: [
    withNotesWorld('/notes/N-4', {
      setup: () => {
        seedMockComments('N-4', 2);
      },
    }),
  ],
  play: async () => {
    const region = await body().findByRole('region', { name: 'Page comments' });
    await expect(await within(region).findByText('Task comment 1')).toBeVisible();
  },
};
