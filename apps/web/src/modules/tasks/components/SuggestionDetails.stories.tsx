import { TaskPeopleProvider } from './story-people';
import type { Meta, StoryObj } from '@storybook/react-vite';
import { expect, within } from 'storybook/test';
import { SuggestionDetails } from './SuggestionDetails';
import { panelStoryTask } from './task-panel-story-data';
import { storyClock, storyViewer } from './story-data';

const meta = {
  title: 'Modules/Tasks/Suggestion',
  component: SuggestionDetails,
  args: {
    task: {
      ...panelStoryTask,
      status: 'suggested',
      created_at: '2026-10-22T12:00:00Z',
      ai_provenance: { model: 'fictional' },
      source: {
        ref: 'M-41',
        anchor: '@01:40',
        excerpt: 'Make the next step clearer in the invitation email.',
        meta: null,
      },
      suggestion: {
        v: 1,
        suggested_by: { type: 'user', user_id: storyViewer.id },
        assignee_hint: storyViewer.id,
        owner_hint: null,
        confidence: 0.9,
        duplicates: [
          { id: 'task-2', key: 'T-2', title: 'Review the invitation flow', similarity: 0.7 },
        ],
        edited_by_person: false,
        reminded_at: null,
        escalated_at: null,
      },
    },
    viewer: storyViewer,
    now: storyClock.now,
    renderChip: (ref, title) => (
      <a
        href={`/r/${ref}`}
        className="inline-flex rounded-md border border-line-2 bg-surface px-2 py-1 text-sm text-fg outline-offset-2 focus-visible:outline-2 focus-visible:outline-accent"
      >
        {ref}
        {title ? ` ${title}` : ''}
      </a>
    ),
  },
  decorators: [
    (Story) => (
      <TaskPeopleProvider>
        <Story />
      </TaskPeopleProvider>
    ),
    (Story) => (
      <main className="m-6 max-w-xl space-y-4 rounded-md border border-line-2 bg-sunken p-4 text-fg">
        <h1 className="text-xl font-semibold">Suggested work</h1>
        <Story />
      </main>
    ),
  ],
} satisfies Meta<typeof SuggestionDetails>;
export default meta;
type Story = StoryObj<typeof meta>;
export const Provenance: Story = {
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    for (const text of ['Suggested', 'AI', '2 days ago', 'Me', 'Possible duplicates'])
      await expect(canvas.getByText(text)).toBeVisible();
    const duplicate = canvas.getByRole('link', { name: 'T-2 Review the invitation flow' });
    duplicate.focus();
    await expect(duplicate).toHaveFocus();
  },
};
export const ManualSuggestion: Story = {
  args: { task: { ...meta.args.task, ai_provenance: null, source: null } },
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    await expect(canvas.getByText('Created manually')).toBeVisible();
    await expect(canvas.queryByText('AI')).toBeNull();
  },
};
