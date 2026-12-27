import type { Meta, StoryObj } from '@storybook/react-vite';
import { expect, within } from 'storybook/test';
import { PILL_VARIANTS, Pill } from './pill';

const meta = {
  title: 'Components/Pill',
  component: Pill,
  args: { children: 'Running' },
} satisfies Meta<typeof Pill>;
export default meta;
type Story = StoryObj<typeof meta>;

export const Default: Story = {};

const LABEL = {
  neutral: 'Neutral',
  run: 'Running',
  idle: 'Idle',
  done: 'Done',
  ship: 'Shipped',
  keep: 'Kept',
  draft: 'Draft',
  rec: 'Recording',
  sched: 'Scheduled',
  accent: 'New',
} as const;

/** Pill has no interaction states; the data states are its variants, each with required text. */
export const States: Story = {
  render: () => (
    <div className="flex flex-wrap items-center gap-2 bg-bg p-3">
      {PILL_VARIANTS.map((variant) => (
        <Pill key={variant} variant={variant}>
          {LABEL[variant]}
        </Pill>
      ))}
    </div>
  ),
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    for (const variant of PILL_VARIANTS) {
      await expect(canvas.getByText(LABEL[variant])).toBeVisible();
    }
  },
};

/** The recording dot pulses; under reduced motion the base guard turns the animation off. */
export const Recording: Story = {
  args: { variant: 'rec', children: 'Recording' },
  play: async ({ canvasElement }) => {
    const dot = canvasElement.querySelector('[data-slot="pill-dot"]');
    await expect(dot).not.toBeNull();
    await expect(dot).toHaveClass('animate-pulse');
  },
};
