import type { Meta, StoryObj } from '@storybook/react-vite';
import { expect, userEvent, waitFor, within } from 'storybook/test';
import { QueryClientProvider } from '@tanstack/react-query';
import { useEffect, useState } from 'react';
import {
  createApiFromRequest,
  type HttpMethod,
  type PlatformPath,
  type RequestOptions,
} from '@/data/api';
import { setDataLayer } from '@/data/current';
import { createDataLayer } from '@/data/layer';
import { createFixtureServices } from '@/test/fixtures/services';
import { newQueryClient, ok } from '@/test/data-layer';
import { withShell } from '@/test/with-shell';
import { ActivityStream } from './ActivityStream';
import type { CommentDto } from './api';

const author = 'u-member';
const root: CommentDto = {
  id: '0198f0c0-2000-7000-8000-000000000001',
  subject_ref: 'T-1',
  subject_id: '0198f0c0-0000-7000-8000-000000001001',
  parent_id: null,
  body_md: 'Ready for a closer look. See [[T-2|the next task]] and ask @tom about the rollout.',
  author_user_id: author,
  author_via: null,
  created_at: '2026-10-24T09:00:00Z',
  version: 1,
  edited_at: null,
  deleted_at: null,
};
const items: CommentDto[] = [
  root,
  {
    ...root,
    id: '0198f0c0-2000-7000-8000-000000000002',
    parent_id: root.id,
    author_user_id: 'tom',
    body_md: 'Looks good. I’ll check the keyboard flow.',
    created_at: '2026-10-24T09:05:00Z',
  },
  {
    ...root,
    id: '0198f0c0-2000-7000-8000-000000000003',
    author_via: {},
    body_md:
      'The task links are consistent.\n\n- [x] References checked\n- [ ] Review the final copy',
    created_at: '2026-10-24T09:10:00Z',
  },
];
const services = createFixtureServices({
  api: createApiFromRequest(
    <T,>(_method: HttpMethod, _path: PlatformPath, options?: RequestOptions) =>
      Promise.resolve(
        ok({ items: options?.query?.['subject'] === 'T-1' ? items : [], next_cursor: null } as T),
      ),
  ),
});

function ActivityStory({
  subject = 'T-1',
  compact = false,
}: {
  subject?: string;
  compact?: boolean;
}) {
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
      <main className="mx-auto max-w-2xl bg-bg p-6 text-fg">
        <p className="mb-3 font-mono text-sm text-fg-3">{subject}</p>
        <h1 className="text-xl font-semibold">Task links</h1>
        <p className="mt-2 text-md text-fg-2">
          A place to discuss the details and keep the next steps together.
        </p>
        <ActivityStream
          subject={subject}
          {...(compact
            ? {
                compact: true,
                headerActions: <button type="button">Subscribe</button>,
                onAttach: () => undefined,
              }
            : {})}
        />
      </main>
    </QueryClientProvider>
  );
}
const meta = {
  title: 'Shell/Comments',
  component: ActivityStory,
  decorators: [withShell({ services })],
  parameters: { layout: 'fullscreen' },
} satisfies Meta<typeof ActivityStory>;
export default meta;
type Story = StoryObj<typeof meta>;
export const Thread: Story = {
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    await expect(await canvas.findByRole('heading', { name: 'Comments' })).toBeVisible();
    await expect(await canvas.findByRole('img', { name: 'Agent' })).toBeVisible();
    await expect(canvas.getByRole('button', { name: /^Comment/ })).toBeVisible();
  },
};
export const Empty: Story = {
  args: { subject: 'T-2' },
  play: async ({ canvasElement }) => {
    await expect(await within(canvasElement).findByText('No comments yet.')).toBeVisible();
  },
};
export const Autocomplete: Story = {
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    await userEvent.click(await canvas.findByRole('button', { name: /^Comment/ }));
    const input = await canvas.findByRole('textbox', { name: 'Comment' });
    await userEvent.type(input, '[[[[billing');
    await expect(
      await within(canvasElement.ownerDocument.body).findByRole('listbox', {
        name: 'Matching items',
      }),
    ).toBeVisible();
    await expect(input).toHaveAttribute('aria-expanded', 'true');
    await expect(input).toHaveAttribute('aria-activedescendant');
  },
};

export const ActiveComposer: Story = {
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    await userEvent.click(await canvas.findByRole('button', { name: /^Comment/ }));
    const input = await canvas.findByRole('textbox', { name: 'Comment' });
    await waitFor(() => expect(input).toHaveFocus());
    await userEvent.type(input, 'A short comment for the next review.');
    await expect(canvas.getByRole('button', { name: 'Submit' })).toBeEnabled();
  },
};

export const Compact: Story = {
  args: { compact: true },
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    await expect(await canvas.findByRole('heading', { name: 'Activity' })).toBeVisible();
    await expect(canvas.getByRole('button', { name: 'Subscribe' })).toBeVisible();
    await expect(await canvas.findByRole('button', { name: /^Comment/ })).toHaveTextContent(
      'Leave a comment…',
    );
    await expect(canvas.getByRole('button', { name: 'Attach file' })).toBeVisible();
  },
};
