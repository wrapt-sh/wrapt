import type { Meta, StoryObj } from '@storybook/react-vite';
import { expect, userEvent, within } from 'storybook/test';
import { announceMockLoopProposal } from '@/mocks/loops';
import { addMockLoopProposal, mockReview } from '@/mocks/review';
import { withLoopsWorld } from './story-world';

/* Waiting for review over the mock Loops world (fictional data): the real route tree. */

const meta = {
  title: 'Loops/Waiting for review',
  parameters: { layout: 'fullscreen' },
} satisfies Meta;
export default meta;

type Story = StoryObj<typeof meta>;

const body = () => within(document.body);
const section = () => body().findByRole('region', { name: 'Waiting for review' });
const row = (field: string, before: string, after: string, extra: object = {}) => ({
  field,
  label: field.charAt(0).toUpperCase() + field.slice(1),
  value_type: 'text' as const,
  before,
  after,
  confidence: 0.9,
  source: { label: `Source of ${field}`, quote: null, ref: null, url: null },
  ...extra,
});

/** L-1: three field proposals in the mockup's table, one Accept and Reject for each proposal. */
export const FieldTable: Story = {
  decorators: [withLoopsWorld('/loops/L-1')],
  play: async () => {
    const panel = await section();
    await expect(
      await within(panel).findByRole('table', { name: 'Proposed field changes' }),
    ).toBeVisible();
    await expect(within(panel).getByTestId('review-count')).toHaveTextContent('3');
  },
};

/** A proposal of two fields is decided as one, an edited value says what it was edited from. */
export const GroupedAndEdited: Story = {
  decorators: [
    withLoopsWorld('/loops/L-1', {
      setup: () => {
        addMockLoopProposal(19, {
          diff: {
            class: 'entity_patch',
            rows: [
              row('seats', '10', '20', { edited: true, proposed: '18' }),
              row('industry', 'Retail', 'Software'),
            ],
          },
          confidence: 0.9,
        });
        announceMockLoopProposal('L-1', 'PC-19');
      },
    }),
  ],
  play: async () => {
    const group = await within(await section()).findByRole('rowgroup', { name: 'Proposal PC-19' });
    await expect(within(group).getAllByRole('button', { name: 'Accept' })).toHaveLength(1);
    await expect(within(group).getByText('edited from 18')).toBeVisible();
  },
};

/** L-4: the posts as cards. No Edit on an outbound post. */
export const PostCards: Story = {
  decorators: [withLoopsWorld('/loops/L-4')],
  play: async () => {
    const card = await within(await section()).findByRole('article', { name: 'Proposal PC-17' });
    await expect(within(card).getByRole('button', { name: 'Approve' })).toBeEnabled();
    await expect(within(card).queryByRole('button', { name: 'Edit' })).toBeNull();
  },
};

/** A long text can be edited, then saved and approved in one step. */
export const EditingText: Story = {
  decorators: [
    withLoopsWorld('/loops/L-4', {
      setup: () => {
        addMockLoopProposal(30, {
          class: 'long_text',
          kind: 'loops.text_edit',
          target_ref: null,
          base_version: null,
          source_ref: 'L-4/run-3',
          diff: {
            class: 'long_text',
            field: 'body',
            before_md: 'Old text',
            after_md: 'New text with a [[T-197]] mention.',
          },
        });
        announceMockLoopProposal('L-4', 'PC-30');
      },
    }),
  ],
  play: async () => {
    const card = await within(await section()).findByRole('article', { name: 'Proposal PC-30' });
    await userEvent.click(within(card).getByRole('button', { name: 'Edit' }));
    await expect(within(card).getByRole('textbox', { name: 'Edit text' })).toBeVisible();
    await expect(within(card).getByRole('button', { name: 'Save and approve' })).toBeVisible();
  },
};

/** Rejecting asks for a reason first. */
export const RejectReason: Story = {
  decorators: [withLoopsWorld('/loops/L-1')],
  play: async () => {
    const group = await within(await section()).findByRole('rowgroup', { name: 'Proposal PC-14' });
    await userEvent.click(within(group).getByRole('button', { name: 'Reject' }));
    const dialog = await body().findByRole('dialog', { name: 'Reject this change' });
    await expect(within(dialog).getByRole('button', { name: 'Reject' })).toBeDisabled();
  },
};

/** The target changed since the proposal: the current value beside the proposed one. */
export const ReviewAgain: Story = {
  decorators: [withLoopsWorld('/loops/L-1')],
  play: async () => {
    const group = await within(await section()).findByRole('rowgroup', { name: 'Proposal PC-14' });
    mockReview.staleNext = true;
    await userEvent.click(within(group).getByRole('button', { name: 'Accept' }));
    const again = await body().findByRole('region', { name: 'Review again' });
    await expect(
      within(again).getByRole('button', { name: 'Approve against current' }),
    ).toBeEnabled();
  },
};

/** Shift-A names every change it would accept and waits for the person to confirm. */
export const AcceptLikeThis: Story = {
  decorators: [
    withLoopsWorld('/loops/L-1', {
      setup: () => {
        addMockLoopProposal(21, {
          diff: { class: 'entity_patch', rows: [row('headcount', '10', '12')] },
          confidence: 0.9,
        });
        addMockLoopProposal(22, {
          target_ref: 'C-tessellate',
          diff: {
            class: 'entity_patch',
            rows: [row('headcount', '20', '22', { confidence: 0.85 })],
          },
          confidence: 0.85,
        });
        announceMockLoopProposal('L-1', 'PC-21');
        announceMockLoopProposal('L-1', 'PC-22');
      },
    }),
  ],
  play: async () => {
    const group = await within(await section()).findByRole('rowgroup', { name: 'Proposal PC-21' });
    await userEvent.click(within(group).getByText('Headcount'));
    await userEvent.keyboard('{Shift>}A{/Shift}');
    const dialog = await body().findByRole('dialog', { name: 'Accept these changes?' });
    await expect(within(dialog).getAllByRole('listitem')).toHaveLength(2);
  },
};
