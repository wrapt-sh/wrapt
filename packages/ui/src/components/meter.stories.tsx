import type { Meta, StoryObj } from '@storybook/react-vite';
import { expect, within } from 'storybook/test';
import { Meter } from './meter';

const meta = { title: 'Components/Meter', component: Meter } satisfies Meta<typeof Meter>;
export default meta;
type Story = StoryObj<typeof meta>;

/** Normal, hot (above 60), full (above 90) and not reported (null). */
export const Levels: Story = {
  args: { label: 'Usage', value: 30 },
  render: () => (
    <div className="flex w-64 flex-col gap-3 bg-surface p-4 text-sm text-fg">
      {[
        ['5-hour window', 30],
        ['Weekly limit', 72],
        ['Daily cap', 96],
        ['Not reported', null],
      ].map(([label, value]) => (
        <div key={String(label)} className="flex flex-col gap-1">
          <span>
            {String(label)}
            {typeof value === 'number' ? ` ${String(value)}%` : ''}
          </span>
          <Meter label={String(label)} value={value as number | null} />
        </div>
      ))}
    </div>
  ),
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    await expect(canvas.getByRole('meter', { name: 'Weekly limit' })).toHaveAttribute(
      'data-level',
      'hot',
    );
    await expect(canvas.getByRole('meter', { name: 'Daily cap' })).toHaveAttribute(
      'data-level',
      'full',
    );
  },
};
