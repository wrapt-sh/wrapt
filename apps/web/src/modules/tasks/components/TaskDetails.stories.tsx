import type { Meta, StoryObj } from '@storybook/react-vite';
import { expect, userEvent, within } from 'storybook/test';
import { useState } from 'react';
import type { TaskType } from '../types';
import { TaskDetails } from './TaskDetails';
import { panelStoryTask } from './task-panel-story-data';
import { storyViewer } from './story-data';

const type: TaskType = {
  key: 'ab',
  label: 'A/B test',
  icon: 'flask',
  color: '',
  template_md: '',
  position: 1,
  archived_at: null,
  fields: [
    {
      id: 'field-1',
      entity_type: 'task',
      key: 'hypothesis',
      label: 'Hypothesis',
      type: 'text',
      position: 1,
      required: true,
      options: { max_len: 2000, max_lines: 3 },
      rule: {},
      archived_at: null,
    },
    {
      id: 'field-2',
      entity_type: 'task',
      key: 'surface',
      label: 'Surface',
      type: 'select',
      position: 2,
      required: false,
      options: { choices: ['web', 'app', 'email'] },
      rule: {},
      archived_at: null,
    },
    {
      id: 'field-3',
      entity_type: 'task',
      key: 'expected_effect',
      label: 'Expected effect',
      type: 'number',
      position: 3,
      required: false,
      options: { min: -100, max: 1000 },
      rule: {},
      archived_at: null,
    },
  ],
};
const meta = {
  title: 'Modules/Tasks/Details',
  component: TaskDetails,
  args: {
    task: {
      ...panelStoryTask,
      type: 'ab',
      custom: {
        hypothesis: 'A clearer invitation increases activation',
        surface: 'web',
        expected_effect: 2.5,
      },
    },
    type,
    viewer: storyViewer,
    seen: [],
    errors: {},
    disabled: false,
    onChange: () => undefined,
  },
  render: function Details(args) {
    const [task, setTask] = useState(args.task);
    return (
      <main className="m-6 max-w-xl text-fg">
        <h1 className="mb-4 text-xl font-semibold">Invitation experiment</h1>
        <TaskDetails
          {...args}
          task={task}
          onChange={(key, value) => {
            setTask((previous) => ({ ...previous, custom: { ...previous.custom, [key]: value } }));
          }}
        />
      </main>
    );
  },
} satisfies Meta<typeof TaskDetails>;
export default meta;
type Story = StoryObj<typeof meta>;
export const TypedFields: Story = {
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    await expect(canvas.getByRole('textbox', { name: 'Hypothesis' })).toBeRequired();
    const number = canvas.getByRole('spinbutton', { name: 'Expected effect' });
    await expect(number).toHaveValue(2.5);
    await userEvent.clear(number);
    await userEvent.type(number, '3.75');
    await expect(number).toHaveValue(3.75);
    await userEvent.click(canvas.getByRole('heading', { name: 'Details' }));
    await expect(
      canvas.getByRole('heading', { name: 'Details' }).closest('details'),
    ).not.toHaveAttribute('open');
    await expect(
      canvas.getByRole('textbox', { name: 'Hypothesis', hidden: true }),
    ).not.toBeVisible();
  },
};
export const FieldError: Story = {
  args: { errors: { '/custom/hypothesis': 'Describe the expected change.' } },
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    await expect(canvas.getByRole('textbox', { name: 'Hypothesis' })).toHaveAttribute(
      'aria-invalid',
      'true',
    );
    await expect(canvas.getByRole('alert')).toHaveTextContent('Describe the expected change.');
  },
};

/** In the task rail: the type's name as the heading, labels beside quiet values. */
export const Rail: Story = {
  args: { rail: true },
  render: (args) => (
    <main className="m-6 w-58 bg-sunken text-fg">
      <h1 className="sr-only">Invitation experiment</h1>
      <h2 className="sr-only">Properties</h2>
      <TaskDetails {...args} />
    </main>
  ),
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    await expect(canvas.getByRole('combobox', { name: 'Surface' })).toBeVisible();
    await expect(canvas.getByRole('textbox', { name: 'Hypothesis' })).toHaveValue(
      'A clearer invitation increases activation',
    );
  },
};
