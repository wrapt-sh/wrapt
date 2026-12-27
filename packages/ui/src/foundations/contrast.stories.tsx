import type { Meta, StoryObj } from '@storybook/react-vite';
import { expect, within } from 'storybook/test';
import { PAIRS } from '../tokens/contrast-pairs';
import { ContrastTable } from './contrast-table';

const meta = {
  title: 'Foundations/Contrast',
  parameters: { layout: 'padded' },
  render: (_args, context) => (
    <ContrastTable theme={context.globals['theme'] === 'dark' ? 'dark' : 'light'} />
  ),
} satisfies Meta;
export default meta;
type Story = StoryObj<typeof meta>;

/** One row per declared pair, for the current theme, and no row that fails. */
export const Pairs: Story = {
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    const rows = canvasElement.querySelectorAll('[data-slot="contrast-row"]');
    await expect(rows).toHaveLength(PAIRS.length);
    await expect(
      canvasElement.querySelectorAll('[data-slot="contrast-row"][data-pass="false"]'),
    ).toHaveLength(0);
    await expect(canvas.queryByText('Fail')).toBeNull();
    await expect(canvas.getAllByText('Pass')).toHaveLength(PAIRS.length);
  },
};
