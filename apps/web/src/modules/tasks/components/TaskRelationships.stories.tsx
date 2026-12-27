import { Button } from '@wrapt/ui';
import type { Meta, StoryObj } from '@storybook/react-vite';
import { useState, type ReactNode } from 'react';
import { expect, userEvent, within } from 'storybook/test';
import { LINK_ROW, LinkRowText } from '@/shell/sdk';
import type { Relation } from '../types';
import { TaskRelationsView } from './TaskRelations';
import { TaskStatusIcon } from './TaskStatus';
import { SubtaskProgress, SubtaskRows } from './TaskSubtasks';
import { storyRows } from './story-data';
import { TaskPeopleProvider } from './story-people';

// Stories have no router and no API: plain links with the rows' own content.
const renderLink = (ref: string, content: ReactNode, className: string) => (
  <a className={className} href={`/r/${ref}`}>
    {content}
  </a>
);
const renderTask = (ref: string, label: string) => (
  <a className={LINK_ROW} href={`/r/${ref}`}>
    <LinkRowText
      icon={<TaskStatusIcon status="todo" />}
      meta={`${label} · ${ref}`}
      title="Fictional task"
    />
  </a>
);
function Relationships() {
  const [rows, setRows] = useState(storyRows);
  const [relations, setRelations] = useState<Relation[]>([
    {
      id: 'blocker',
      kind: 'blocks',
      from: 'T-2',
      to: 'T-1',
      created_at: '2026-10-24T10:00:00Z',
      created_by: 'person-1',
    },
    {
      id: 'related',
      kind: 'relates_to',
      from: 'T-1',
      to: 'T-3',
      created_at: '2026-10-24T10:00:00Z',
      created_by: 'person-1',
    },
  ]);
  return (
    <main className="m-6 max-w-2xl space-y-6 text-fg">
      <h1 className="text-xl font-semibold">Task relationships</h1>
      <section aria-label="Sub-tasks" className="space-y-3">
        <h2 className="text-lg font-semibold">Sub-tasks</h2>
        <SubtaskProgress counts={{ total: 5, done: 3 }} />
        <TaskPeopleProvider>
          <SubtaskRows rows={rows} renderLink={renderLink} />
        </TaskPeopleProvider>
        <Button
          size="sm"
          onClick={() => {
            setRows((previous) => previous.map((row) => ({ ...row, status: 'done' })));
          }}
        >
          Complete visible sub-tasks
        </Button>
      </section>
      <section aria-label="Relations" className="space-y-3">
        <h2 className="text-lg font-semibold">Relations</h2>
        <TaskRelationsView
          taskKey="T-1"
          relations={relations}
          disabled={false}
          renderTask={renderTask}
          onRemove={(relation) => {
            setRelations((previous) => previous.filter((r) => r.id !== relation.id));
          }}
        />
      </section>
    </main>
  );
}
const meta = {
  title: 'Modules/Tasks/Relationships',
  render: () => <Relationships />,
} satisfies Meta;
export default meta;
type Story = StoryObj<typeof meta>;
export const ChildrenAndBlockers: Story = {
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    await expect(canvas.getByText('3/5 done')).toBeVisible();
    await expect(
      within(canvas.getByRole('group', { name: 'Blocked by' })).getByRole('link', {
        name: /Blocked by · T-2 Fictional task$/,
      }),
    ).toHaveAttribute('href', '/r/T-2');
    await userEvent.click(canvas.getByRole('button', { name: 'Remove relation with T-2' }));
    await expect(canvas.queryByRole('group', { name: 'Blocked by' })).toBeNull();
    canvas.getByRole('button', { name: 'Complete visible sub-tasks' }).focus();
    await userEvent.keyboard('{Enter}');
    await expect(canvas.getAllByRole('img', { name: 'Done' })).toHaveLength(2);
  },
};
