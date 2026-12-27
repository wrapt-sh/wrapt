import { TaskPeopleProvider, storyTeammate } from './story-people';
import { usePeopleLookup } from '@/shell/sdk';
import type { Meta, StoryObj } from '@storybook/react-vite';
import { useState } from 'react';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { QuickAdd } from './QuickAdd';
import { expect, userEvent, within } from 'storybook/test';
import { TaskGroupHeader, groupLabel } from './TaskGroup';
import { DUE_BUCKETS } from '../model/dates';
import type { GroupKey } from '../types';
import { TaskRowView } from './TaskRow';
import { storyClock, storyRows, storyTypes, storyViewer } from './story-data';

function Demo() {
  const [message, setMessage] = useState('');
  const [adding, setAdding] = useState(false);
  const [client] = useState(() => new QueryClient());
  return (
    <QueryClientProvider client={client}>
      <section aria-label="Task list" className="bg-bg text-fg">
        <TaskGroupHeader
          bucket={{ key: 'todo', count: 2, items: storyRows }}
          group="status"
          label="To do"
          onNewTask={(prefill) => {
            setMessage(`New task: ${prefill.status ?? ''}`);
            setAdding(true);
          }}
        />
        {adding && (
          <QuickAdd
            label="To do"
            prefill={{ status: 'todo' }}
            onClose={() => {
              setAdding(false);
            }}
          />
        )}
        {storyRows.map((task) => (
          <TaskRowView
            key={task.key}
            task={task}
            viewer={storyViewer}
            types={storyTypes}
            {...storyClock}
            manual={false}
            onMove={(status) => {
              setMessage(`${task.key}: ${status}`);
            }}
          />
        ))}
        <p role="status" className="px-6 py-2 text-sm text-fg-2">
          {message}
        </p>
      </section>
    </QueryClientProvider>
  );
}
const meta = {
  decorators: [
    (Story) => (
      <TaskPeopleProvider>
        <Story />
      </TaskPeopleProvider>
    ),
  ],
  title: 'Modules/Tasks/List group',
  render: () => <Demo />,
  parameters: { layout: 'fullscreen' },
} satisfies Meta;
export default meta;
type Story = StoryObj<typeof meta>;
export const Rows: Story = {
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    await expect(canvas.getByRole('heading', { name: 'To do 2' })).toBeVisible();
    await expect(
      canvas.getByRole('link', { name: 'Make onboarding easier to follow' }),
    ).toBeVisible();
    await expect(canvas.queryByRole('textbox', { name: /Quick add/ })).toBeNull();
    await userEvent.click(canvas.getByRole('button', { name: 'New task in To do' }));
    await expect(await canvas.findByRole('textbox', { name: 'Quick add in To do' })).toHaveFocus();
    await expect(canvas.getByRole('status')).toHaveTextContent('New task: todo');
    await userEvent.pointer({
      keys: '[MouseRight]',
      target: canvas.getByRole('link', { name: 'Make onboarding easier to follow' }),
    });
    await expect(
      await within(document.body).findByRole('menuitem', { name: /^Status/ }),
    ).toBeVisible();
    await expect(within(document.body).queryByRole('menuitem', { name: 'Move up' })).toBeNull();
    await userEvent.keyboard('{Escape}');
  },
};

function GroupedHeaders({ group, keys }: { group: string; keys: readonly GroupKey[] }) {
  const [message, setMessage] = useState('');
  const { people } = usePeopleLookup(
    group === 'assignee' ? keys.map((key) => (key === null ? null : String(key))) : [],
  );
  return (
    <main className="bg-bg py-4 text-fg">
      <h1 className="mb-4 px-6 text-xl font-semibold">Grouped tasks</h1>
      {keys.map((key) => (
        <TaskGroupHeader
          key={String(key)}
          bucket={{ key, count: 2, items: storyRows }}
          group={group}
          label={groupLabel(key, group, storyViewer, storyTypes, storyRows, people)}
          clock={storyClock}
          onNewTask={(prefill) => {
            setMessage(JSON.stringify(prefill));
          }}
        />
      ))}
      <p role="status" className="px-6 py-2 text-sm text-fg-2">
        {message}
      </p>
    </main>
  );
}
export const Assignees: Story = {
  render: () => <GroupedHeaders group="assignee" keys={[storyViewer.id, storyTeammate.id, null]} />,
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    await expect(
      await canvas.findByRole('heading', { name: `${storyTeammate.display_name} 2` }),
    ).toBeVisible();
    await expect(canvas.getByRole('heading', { name: `${storyViewer.name} 2` })).toBeVisible();
    await expect(canvas.getByRole('heading', { name: 'Unassigned 2' })).toBeVisible();
  },
};
export const DueBuckets: Story = {
  render: () => <GroupedHeaders group="due" keys={[...DUE_BUCKETS, null]} />,
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    await expect(canvas.getByRole('heading', { name: 'Overdue 2' })).toBeVisible();
    await expect(canvas.getByRole('heading', { name: 'No due date 2' })).toBeVisible();
    await userEvent.click(canvas.getByRole('button', { name: 'New task in This week' }));
    await expect(canvas.getByRole('status')).toHaveTextContent('2026-10-25');
  },
};
export const Labels: Story = {
  render: () => <GroupedHeaders group="labels" keys={['Product', null]} />,
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    await expect(canvas.getByRole('heading', { name: 'No label 2' })).toBeVisible();
    await userEvent.click(canvas.getByRole('button', { name: 'New task in Product' }));
    await expect(canvas.getByRole('status')).toHaveTextContent('"labels":["Product"]');
  },
};
export const Parent: Story = {
  render: () => <GroupedHeaders group="parent" keys={['T-1', null]} />,
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    await expect(
      canvas.getByRole('heading', { name: 'T-1 · Make onboarding easier to follow 2' }),
    ).toBeVisible();
    await userEvent.click(
      canvas.getByRole('button', { name: 'New task in T-1 · Make onboarding easier to follow' }),
    );
    await expect(canvas.getByRole('status')).toHaveTextContent('"parent":"T-1"');
  },
};
