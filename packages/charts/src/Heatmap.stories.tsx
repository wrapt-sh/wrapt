import type { Decorator, Meta, StoryObj } from '@storybook/react-vite';
import { Heatmap } from './Heatmap';

const panel: Decorator = (Story) => (
  <div style={{ width: 720, background: 'var(--surface)', padding: 16 }}>
    <Story />
  </div>
);

const meta = {
  title: 'Charts/Heatmap',
  component: Heatmap,
  decorators: [panel],
  args: {
    title: 'Weekly retention by signup cohort',
    cols: Array.from({ length: 8 }, (_, i) => `W${String(i)}`),
    rows: [
      { id: 'a', label: 'Sep 7', size: 41, values: [100, 71, 63, 58, 55, 52, 50, 49] },
      { id: 'b', label: 'Sep 14', size: 38, values: [100, 69, 61, 56, 54, 51, 49, null] },
      { id: 'c', label: 'Sep 21', size: 44, values: [100, 70, 62, 57, 53, 50, null, null] },
      { id: 'd', label: 'Sep 28', size: 52, values: [100, 79, 70, 64, null, null, null, null] },
    ],
  },
} satisfies Meta<typeof Heatmap>;

export default meta;
type Story = StoryObj<typeof meta>;

export const Retention: Story = {};
export const WithRowMarker: Story = {
  args: {
    renderRowMarker: (row) => (row.id === 'd' ? <span aria-label="after T-197">T-197</span> : null),
  },
};
export const Empty: Story = { args: { rows: [] } };
export const Loading: Story = { args: { status: 'loading' } };
export const Error: Story = { args: { status: 'error' } };
