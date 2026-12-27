import type { Meta, StoryObj } from '@storybook/react-vite';
import { expect, within } from 'storybook/test';
import { QueryClientProvider } from '@tanstack/react-query';
import { useEffect, useState } from 'react';
import { createApiFromRequest } from '@/data/api';
import { setDataLayer } from '@/data/current';
import { createDataLayer } from '@/data/layer';
import { MOCK_USERS } from '@/mocks/fixtures';
import { mockReview } from '@/mocks/review';
import { createFixtureServices } from '@/test/fixtures/services';
import { newQueryClient, ok, problem } from '@/test/data-layer';
import { withShell } from '@/test/with-shell';
import { useShellServices } from '@/shell/services';
import { ReviewQueue } from './ReviewQueue';

const items = [...mockReview.items.values()].filter(
  (proposal) =>
    !proposal.test &&
    proposal.state === 'pending' &&
    proposal.reviewers.includes(MOCK_USERS[0]?.user.id ?? ''),
);
function servicesFor(mode: 'grouped' | 'empty' | 'error') {
  const services = createFixtureServices({
    api: createApiFromRequest(<T,>() =>
      Promise.resolve(
        mode === 'error'
          ? problem(500, 'internal')
          : ok({ items: mode === 'empty' ? [] : items, next_cursor: null } as T),
      ),
    ),
  });
  return {
    ...services,
    user: { ...services.user, id: MOCK_USERS[0]?.user.id ?? services.user.id },
  };
}
function ReviewStory() {
  const services = useShellServices();
  const [state] = useState(() => {
    const queryClient = newQueryClient();
    const layer = createDataLayer(queryClient, {
      registry: services.registry,
      viewer: () => ({ role: services.user.role, features: services.features }),
    });
    setDataLayer(layer);
    return { queryClient, layer };
  });
  useEffect(
    () => () => {
      state.layer.dispose();
      state.queryClient.clear();
      setDataLayer(undefined);
    },
    [state],
  );
  return (
    <QueryClientProvider client={state.queryClient}>
      <div className="bg-bg text-fg">
        <h1 className="border-b border-line px-4 py-3 text-lg font-semibold">Inbox · Review</h1>
        <ReviewQueue />
      </div>
    </QueryClientProvider>
  );
}
const meta = {
  title: 'Shell/Review queue',
  component: ReviewStory,
  parameters: { layout: 'fullscreen' },
} satisfies Meta<typeof ReviewStory>;
export default meta;
type Story = StoryObj<typeof meta>;
export const Grouped: Story = {
  decorators: [withShell({ services: servicesFor('grouped'), url: '/inbox/review' })],
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    await expect(await canvas.findByRole('list', { name: 'Review proposals' })).toBeVisible();
    await expect(canvas.getByRole('heading', { name: 'TH-7 2 proposals' })).toBeVisible();
    await expect(canvas.getByRole('link', { name: /^Open PC-1:/ })).toBeVisible();
  },
};
export const Empty: Story = {
  decorators: [withShell({ services: servicesFor('empty'), url: '/inbox/review' })],
  play: async ({ canvasElement }) => {
    await expect(
      await within(canvasElement).findByText('Nothing is waiting for your review'),
    ).toBeVisible();
  },
};
export const Error: Story = {
  decorators: [withShell({ services: servicesFor('error'), url: '/inbox/review' })],
  play: async ({ canvasElement }) => {
    await expect(await within(canvasElement).findByRole('alert')).toHaveTextContent(
      'Could not load review proposals',
    );
  },
};
