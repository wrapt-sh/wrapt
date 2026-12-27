import { UploadError, type UploadFileOptions } from '@wrapt/api-client/files';
import type { Meta, StoryObj } from '@storybook/react-vite';
import { expect, userEvent, within } from 'storybook/test';
import type { TaskAttachment } from '../types';
import { TaskAttachments } from './TaskAttachments';
import { storyViewer } from './story-data';

const image =
  'data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+jRZkAAAAASUVORK5CYII=';
const files: TaskAttachment[] = [
  {
    id: 'flow',
    filename: 'onboarding.png',
    content_type: 'image/png',
    size_bytes: 2048,
    created_at: '2026-10-24T12:00:00Z',
    created_by: storyViewer.id,
    created_by_name: storyViewer.name,
    agent_ref: null,
    content_url: image,
  },
  {
    id: 'brief',
    filename: 'launch-brief.txt',
    content_type: 'text/plain',
    size_bytes: 580,
    created_at: '2026-10-24T12:01:00Z',
    created_by: 'tom',
    created_by_name: 'Tom Vale',
    agent_ref: null,
    content_url: '/api/v1/files/brief/content',
  },
];
const meta = {
  title: 'Modules/Tasks/Attachments',
  component: TaskAttachments,
  args: {
    taskKey: 'T-1',
    attachments: [],
    viewer: storyViewer,
    people: [{ id: 'tom', name: 'Tom Vale' }],
  },
  decorators: [
    (Story) => (
      <main className="m-6 max-w-xl bg-bg text-fg">
        <h1 className="mb-4 text-xl font-semibold">Task attachments</h1>
        <h2 className="sr-only">Task details</h2>
        <Story />
      </main>
    ),
  ],
} satisfies Meta<typeof TaskAttachments>;
export default meta;
type Story = StoryObj<typeof meta>;
export const Empty: Story = {
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    await expect(canvas.getByText('No attachments yet.')).toBeVisible();
    await expect(canvas.getByRole('button', { name: 'Attach files' })).toBeVisible();
  },
};
export const WithFiles: Story = {
  args: { attachments: files },
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    await expect(canvas.getByRole('img', { name: 'onboarding.png' })).toBeVisible();
    await expect(canvas.getByText('Tom Vale')).toBeVisible();
    await expect(canvas.getByRole('link', { name: 'Download launch-brief.txt' })).toHaveAttribute(
      'href',
      '/api/v1/files/brief/content',
    );
  },
};
export const Uploading: Story = {
  args: {
    upload: (options: UploadFileOptions) => {
      options.onProgress?.({ loaded: 2, total: 5 });
      return new Promise<never>((_resolve, reject) => {
        options.signal?.addEventListener('abort', () => {
          reject(new UploadError('aborted'));
        });
      });
    },
  },
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    await userEvent.upload(
      canvas.getByLabelText('Attach files'),
      new File(['hello'], 'launch-brief.txt', { type: 'text/plain' }),
    );
    await expect(
      canvas.getByRole('progressbar', { name: 'Uploading launch-brief.txt' }),
    ).toHaveAttribute('value', '40');
    await expect(
      canvas.getByRole('button', { name: 'Cancel upload of launch-brief.txt' }),
    ).toBeVisible();
  },
};
export const Error: Story = {
  args: { upload: () => Promise.reject(new UploadError('network')) },
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    await userEvent.upload(
      canvas.getByLabelText('Attach files'),
      new File(['hello'], 'launch-brief.txt', { type: 'text/plain' }),
    );
    await expect(await canvas.findByRole('alert')).toHaveTextContent(
      'The upload connection failed. Try again.',
    );
    await expect(
      canvas.getByRole('button', { name: 'Retry upload of launch-brief.txt' }),
    ).toBeVisible();
  },
};
export const RemoveConfirmation: Story = {
  args: { attachments: files },
  play: async ({ canvasElement }) => {
    await userEvent.click(
      within(canvasElement).getByRole('button', { name: 'Remove launch-brief.txt' }),
    );
    await expect(
      await within(document.body).findByRole('dialog', { name: 'Remove launch-brief.txt?' }),
    ).toBeVisible();
  },
};
