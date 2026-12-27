import type { Decorator, Meta, StoryObj } from '@storybook/react-vite';
import { TimeSeriesChart, type TimeSeries } from './TimeSeriesChart';
import { ANNOTATIONS, WEEKS, activation, pct, signups } from './fixtures';

const panel: Decorator = (Story) => (
  <div style={{ width: 720, background: 'var(--surface)', padding: 16 }}>
    <Story />
  </div>
);

const meta = {
  title: 'Charts/TimeSeriesChart',
  component: TimeSeriesChart,
  decorators: [panel],
  args: {
    title: 'Activation rate',
    height: 260,
    grain: 'week',
    variant: 'panel',
    series: [activation()],
  },
} satisfies Meta<typeof TimeSeriesChart>;

export default meta;
type Story = StoryObj<typeof meta>;

const SLOTS = [1, 2, 3, 4, 5, 6] as const;
const manySeries: TimeSeries[] = [
  ...SLOTS.map((slot) => ({
    id: `s${String(slot)}`,
    label: `Plan ${String(slot)}`,
    slot,
    data: WEEKS.map((x, i) => ({ x, y: 40 + slot * 12 + Math.sin(i / 2 + slot) * 10 })),
  })),
  { id: 'other', label: 'Other', slot: 'other', data: WEEKS.map((x, i) => ({ x, y: 20 + i })) },
];

export const OneSeries: Story = {
  args: { area: true, yFormat: pct, yAxisFormat: pct, y: { min: 20 }, annotations: ANNOTATIONS },
};

export const TwoSeries: Story = {
  args: {
    title: 'Activation and signups',
    series: [activation(), signups()],
    yFormat: 'compact',
    endLabels: true,
  },
};

export const SixSeriesAndOther: Story = {
  args: { title: 'Revenue by plan', series: manySeries, yFormat: 'compact' },
};

export const WithCompare: Story = {
  args: {
    compare: { label: 'Previous period', data: WEEKS.map((x, i) => ({ x, y: 22 + i * 0.4 })) },
    yFormat: pct,
    yAxisFormat: pct,
    y: { min: 20 },
  },
};

export const GapInData: Story = {
  args: {
    series: [
      {
        ...activation(),
        data: activation().data.map((p, i) => (i === 5 || i === 6 ? { ...p, y: null } : p)),
      },
    ],
    yFormat: pct,
    yAxisFormat: pct,
    y: { min: 20 },
  },
};

export const NegativeValues: Story = {
  args: {
    title: 'Net new MRR',
    series: [
      {
        id: 'net',
        label: 'Net new MRR',
        slot: 3,
        data: WEEKS.map((x, i) => ({ x, y: (i - 5) * 120 })),
      },
    ],
    yFormat: 'compact',
  },
};

export const Captioned: Story = {
  args: { variant: 'figure', yFormat: pct, yAxisFormat: pct, y: { min: 20 } },
};

export const Empty: Story = { args: { series: [{ ...activation(), data: [] }] } };
export const Loading: Story = { args: { status: 'loading' } };
export const Error: Story = {
  args: { status: 'error', errorMessage: 'Query failed', onRetry: () => undefined },
};
export const Refetching: Story = {
  args: { refetching: true, yFormat: pct, yAxisFormat: pct, y: { min: 20 } },
};
