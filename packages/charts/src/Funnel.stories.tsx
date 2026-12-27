import type { Decorator, Meta, StoryObj } from '@storybook/react-vite';
import { Funnel } from './Funnel';

const panel: Decorator = (Story) => (
  <div style={{ width: 720, background: 'var(--surface)', padding: 16 }}>
    <Story />
  </div>
);

const meta = {
  title: 'Charts/Funnel',
  component: Funnel,
  decorators: [panel],
  args: {
    title: 'Activation funnel, last 30 days',
    steps: [
      'Signed up',
      'Connected a repo',
      'Generated reports',
      'First import',
      'Passed a Quality Check',
    ],
    series: [{ id: 'all', label: 'All workspaces', values: [1000, 640, 410, 320, 190] }],
  },
} satisfies Meta<typeof Funnel>;

export default meta;
type Story = StoryObj<typeof meta>;

export const OneSeries: Story = {};
export const Compared: Story = {
  args: {
    series: [
      { id: 'a', label: 'A: connect repo first', values: [500, 300, 190, 140, 80] },
      { id: 'b', label: 'B: reports first', values: [500, 340, 230, 180, 110] },
    ],
  },
};
export const Empty: Story = { args: { series: [] } };
export const Loading: Story = { args: { status: 'loading' } };
export const Error: Story = { args: { status: 'error' } };
