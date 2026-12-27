import { ApiError } from '@wrapt/api-client/query';
import type { Meta, StoryObj } from '@storybook/react-vite';
import { expect, fn, screen, userEvent } from 'storybook/test';
import { BootError } from './BootError';

const meta = {
  title: 'Shell/BootError',
  component: BootError,
  args: { onRetry: fn() },
  parameters: { layout: 'fullscreen' },
} satisfies Meta<typeof BootError>;
export default meta;

type Story = StoryObj<typeof meta>;

/** The server cannot be reached; Retry has focus and runs the boot sequence again. */
export const Unreachable: Story = {
  args: { error: new ApiError({ kind: 'network', status: 0 }) },
  play: async ({ args }) => {
    await expect(screen.getByRole('alert')).toHaveTextContent('could not be reached');
    const retry = screen.getByRole('button', { name: 'Retry' });
    await expect(retry).toHaveFocus();
    await userEvent.click(retry);
    await expect(args.onRetry).toHaveBeenCalledOnce();
  },
};

/** The server answered 5xx. */
export const ServerError: Story = {
  args: { error: new ApiError({ kind: 'server', status: 503 }) },
  play: async () => {
    await expect(screen.getByRole('alert')).toHaveTextContent('having a problem');
  },
};

/** A retry is running: the button is disabled. */
export const Retrying: Story = {
  args: { error: new ApiError({ kind: 'network', status: 0 }), retrying: true },
  play: async () => {
    await expect(screen.getByRole('button', { name: 'Retrying…' })).toBeDisabled();
  },
};
