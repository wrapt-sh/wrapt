import type { Decorator, Meta, StoryObj } from '@storybook/react-vite';
import { Sparkline } from './Sparkline';

const panel: Decorator = (Story) => (
  <div style={{ background: 'var(--surface)', padding: 16 }}>
    <Story />
  </div>
);

const meta = {
  title: 'Charts/Sparkline',
  component: Sparkline,
  decorators: [panel],
  args: {
    data: [182, 188, 193, 205, 211, 218, 224, 233, 241, 262, 281, 298],
    width: 120,
    height: 32,
  },
} satisfies Meta<typeof Sparkline>;

export default meta;
type Story = StoryObj<typeof meta>;

export const Default: Story = {};
export const SecondSlot: Story = { args: { slot: 2 } };
export const Declining: Story = { args: { data: [9, 8, 8, 6, 5, 3] } };
export const WithGap: Story = { args: { data: [1, 3, null, 4, 6] } };
