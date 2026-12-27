import type { Meta, StoryObj } from '@storybook/react-vite';
import { expect, userEvent, waitFor, within } from 'storybook/test';
import { storyClock, storyRows, storyTypes, storyViewer } from './story-data';
import { TaskPeopleProvider } from './story-people';
import { TaskRowView } from './TaskRow';

const task = storyRows[0];
if (!task) throw new Error('Missing story task');

/** The context menu of a list row, opened with the keyboard (Shift+F10). */
const meta = {
  title: 'Modules/Tasks/Context menu',
  component: TaskRowView,
  args: {
    task,
    viewer: storyViewer,
    types: storyTypes,
    ...storyClock,
    manual: true,
    before: undefined,
    after: storyRows[1],
    onMove: () => undefined,
    onNewTask: () => undefined,
  },
  decorators: [
    (Story) => (
      <TaskPeopleProvider>
        <div className="min-h-[560px] bg-bg py-6 text-fg">
          <Story />
        </div>
      </TaskPeopleProvider>
    ),
  ],
  parameters: { layout: 'fullscreen' },
} satisfies Meta<typeof TaskRowView>;
export default meta;
type Story = StoryObj<typeof meta>;

const body = () => within(document.body);

export const Open: Story = {
  play: async ({ canvasElement }) => {
    within(canvasElement).getByRole('link', { name: task.title }).focus();
    await userEvent.keyboard('{Shift>}{F10}{/Shift}');
    await expect(await body().findByRole('menu', { name: 'T-1 actions' })).toBeVisible();
    await expect(body().getByRole('menuitem', { name: /^Status/ })).toBeVisible();
    await expect(body().getByRole('menuitem', { name: 'Create related' })).toBeVisible();
    await expect(body().getByRole('menuitem', { name: /^Delete/ })).toBeVisible();
    await expect(body().getByRole('menuitem', { name: 'Move down' })).toBeVisible();
  },
};

export const PrioritySubmenu: Story = {
  play: async ({ canvasElement }) => {
    within(canvasElement).getByRole('link', { name: task.title }).focus();
    await userEvent.keyboard('{Shift>}{F10}{/Shift}');
    await userEvent.click(await body().findByRole('menuitem', { name: /^Priority/ }));
    const filter = await body().findByRole('combobox', { name: 'Change priority to…' });
    await waitFor(async () => {
      await expect(filter).toHaveFocus();
    });
    await expect(body().getByRole('option', { name: /High/ })).toHaveAttribute(
      'aria-selected',
      'true',
    );
  },
};
