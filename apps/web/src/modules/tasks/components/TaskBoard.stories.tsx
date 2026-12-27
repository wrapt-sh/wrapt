import { TaskPeopleProvider } from './story-people';
import type { Meta, StoryObj } from '@storybook/react-vite';
import { useState } from 'react';
import { expect, userEvent, within } from 'storybook/test';
import { TaskBoardView } from './TaskBoard';
import { storyClock, storyRows, storyTypes, storyViewer } from './story-data';
import type { TaskStatus } from '../types';

function Demo() {
  const [rows, setRows] = useState(storyRows);
  const [prefill, setPrefill] = useState('');
  return (
    <div className="bg-bg text-fg">
      <TaskBoardView
        viewer={storyViewer}
        types={storyTypes}
        {...storyClock}
        manual
        buckets={['todo', 'in_progress'].map((key) => ({
          key,
          count: rows.filter((r) => r.status === key).length,
          items: rows.filter((r) => r.status === key),
        }))}
        paging={() => ({ more: false, loading: false, error: null, load: () => undefined })}
        onMove={(move) => {
          setRows((current) =>
            current.map((r) =>
              `${r.status}:${r.key}` === move.itemId ? { ...r, status: move.to as TaskStatus } : r,
            ),
          );
        }}
        onNewTask={(value) => {
          setPrefill(value.status ?? '');
        }}
        onOpenList={() => undefined}
      />
      <p role="status" aria-label="New task prefill" className="px-6 text-sm text-fg-2">
        {prefill ? `New task: ${prefill}` : ''}
      </p>
    </div>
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
  title: 'Modules/Tasks/Board',
  render: () => <Demo />,
  parameters: { layout: 'fullscreen' },
} satisfies Meta;
export default meta;
type Story = StoryObj<typeof meta>;
export const Columns: Story = {
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    await expect(canvas.getByRole('heading', { name: 'To do 2' })).toBeVisible();
    await expect(canvas.getByText('3/5')).toBeVisible();
    await expect(canvas.getByText('Oct 23')).toHaveAttribute('title', 'Overdue');
    await userEvent.click(canvas.getByRole('button', { name: 'New task in To do' }));
    await expect(canvas.getByRole('status', { name: 'New task prefill' })).toHaveTextContent(
      'New task: todo',
    );
    await expect(canvas.queryByRole('button', { name: /^Actions for/ })).toBeNull();
    await userEvent.pointer({
      keys: '[MouseRight]',
      target: canvas.getByRole('link', { name: 'Make onboarding easier to follow' }),
    });
    await expect(
      await within(document.body).findByRole('menuitem', { name: /^Priority/ }),
    ).toBeVisible();
    await userEvent.keyboard('{Escape}');
  },
};
