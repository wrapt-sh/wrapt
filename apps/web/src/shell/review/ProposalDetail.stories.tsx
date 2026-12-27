import type { Meta, StoryObj } from '@storybook/react-vite';
import { expect, userEvent, within } from 'storybook/test';
import { QueryClientProvider } from '@tanstack/react-query';
import { useEffect, useState } from 'react';
import { createApiFromRequest } from '@/data/api';
import { setDataLayer } from '@/data/current';
import { createDataLayer } from '@/data/layer';
import { MOCK_USERS } from '@/mocks/fixtures';
import { mockReview } from '@/mocks/review';
import { useShellServices } from '@/shell/services';
import { newQueryClient, ok } from '@/test/data-layer';
import { createFixtureServices } from '@/test/fixtures/services';
import { withShell } from '@/test/with-shell';
import type { Proposal } from './api';
import { ProposalDetail } from './ProposalDetail';

function fixture(key: string, patch: Partial<Proposal> = {}): Proposal {
  const source = mockReview.items.get(key);
  if (!source) throw new Error(`Missing proposal ${key}`);
  return { ...structuredClone(source), ...patch };
}
function servicesFor(proposal: Proposal) {
  const base = createFixtureServices({
    api: createApiFromRequest(<T,>() => Promise.resolve(ok(structuredClone(proposal) as T))),
  });
  return {
    ...base,
    user: { ...base.user, id: MOCK_USERS[0]?.user.id ?? base.user.id, role: 'admin' as const },
  };
}
function DetailStory({ proposalKey }: { proposalKey: string }) {
  const services = useShellServices();
  const [state] = useState(() => {
    const queryClient = newQueryClient();
    const layer = createDataLayer(queryClient, {
      registry: services.registry,
      viewer: () => ({ role: services.user.role, features: [] }),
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
      <main className="mx-auto max-w-4xl bg-bg text-fg">
        <h1 className="border-b border-line px-5 py-3 text-lg font-semibold">Review</h1>
        <ProposalDetail proposalKey={proposalKey} onClose={() => undefined} />
      </main>
    </QueryClientProvider>
  );
}
const meta = {
  title: 'Shell/Proposal detail',
  component: DetailStory,
  parameters: { layout: 'fullscreen' },
  play: async ({ canvasElement, args }) => {
    await expect(
      await within(canvasElement).findByRole('heading', { name: args.proposalKey }),
    ).toBeVisible();
    await expect(await within(canvasElement).findByText(/tasks\./)).toBeVisible();
  },
} satisfies Meta<typeof DetailStory>;
export default meta;
type Story = StoryObj<typeof meta>;
function story(key: string, patch: Partial<Proposal> = {}): Story {
  return {
    args: { proposalKey: key },
    decorators: [withShell({ services: servicesFor(fixture(key, patch)) })],
  };
}
export const PendingPatch: Story = story('PC-1');
export const LongText: Story = story('PC-2');
export const Creation: Story = story('PC-3');
export const Outbound: Story = story('PC-8');
export const Failed: Story = story('PC-4');
export const Applied: Story = story('PC-5');
export const Test: Story = story('PC-6');
export const Redacted: Story = story('PC-1', { redacted: true });
export const Stale: Story = story('PC-1', { stale_at: '2026-10-24T09:00:00Z' });
export const Editing: Story = {
  ...story('PC-1'),
  play: async ({ canvasElement }) => {
    await userEvent.click(
      await within(canvasElement).findByRole('button', { name: 'Edit & approve' }),
    );
    await expect(
      await within(document.body).findByRole('dialog', { name: 'Edit & approve' }),
    ).toBeVisible();
  },
};
export const Rejecting: Story = {
  ...story('PC-1'),
  play: async ({ canvasElement }) => {
    await userEvent.click(await within(canvasElement).findByRole('button', { name: 'Reject' }));
    await expect(
      await within(document.body).findByRole('dialog', { name: 'Reject proposal' }),
    ).toBeVisible();
  },
};
