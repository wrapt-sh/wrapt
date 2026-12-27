import type { Meta, StoryObj } from '@storybook/react-vite';
import { expect, fn, within } from 'storybook/test';
import { createFixtureServices } from '@/test/fixtures/services';
import { withShell } from '@/test/with-shell';
import { EmptyState, ErrorState, LoadingState, NoAccessState, NotFoundState } from './States';

const meta = {
  title: 'Shell/States',
  parameters: { layout: 'padded' },
  decorators: [withShell({ services: createFixtureServices({ role: 'member' }) })],
} satisfies Meta;
export default meta;

type Story = StoryObj<typeof meta>;

export const Loading: Story = {
  render: () => <LoadingState label="Loading sessions" />,
  play: async ({ canvasElement }) => {
    await expect(within(canvasElement).getByRole('status')).toHaveTextContent('Loading sessions');
  },
};

export const Empty: Story = {
  render: () => <EmptyState title="No tokens yet">Create one to use the wrapt CLI.</EmptyState>,
  play: async ({ canvasElement }) => {
    await expect(within(canvasElement).getByText('No tokens yet')).toBeVisible();
  },
};

export const ErrorWithRetry: Story = {
  render: () => <ErrorState title="Couldn't load your sessions" onRetry={fn()} />,
  play: async ({ canvasElement }) => {
    await expect(within(canvasElement).getByRole('button', { name: 'Retry' })).toBeVisible();
  },
};

export const NotFound: Story = {
  render: () => <NotFoundState title="Section not found" />,
  play: async ({ canvasElement }) => {
    await expect(within(canvasElement).getByRole('link', { name: 'Go to Home' })).toBeVisible();
  },
};

export const NoAccess: Story = {
  render: () => <NoAccessState />,
  play: async ({ canvasElement }) => {
    await expect(within(canvasElement).getByText("You don't have access to this")).toBeVisible();
  },
};
