import { Button } from '@wrapt/ui';
import type { Meta, StoryObj } from '@storybook/react-vite';
import { useState } from 'react';
import { expect, userEvent, within } from 'storybook/test';
import type { CodeLink } from '../types';
import { TaskPullRequestsView } from './TaskPullRequests';

const at = '2026-10-24T10:00:00Z';
function pull(number: number, partial: Partial<CodeLink>): CodeLink {
  return {
    id: `pull-${String(number)}`,
    kind: 'pr',
    provider: 'github',
    repository: { id: 1, full_name: 'acme-example/app' },
    number,
    branch: null,
    url: `https://github.com/acme-example/app/pull/${String(number)}`,
    title: 'Fictional change',
    state: 'open',
    closing: true,
    source: 'api',
    author: { login: 'sam-example', user: null },
    created_at: at,
    updated_at: at,
    ...partial,
  };
}
const links: CodeLink[] = [
  pull(118, {
    title:
      'Show seat changes in the invitation preview with a deliberately long title that must truncate',
    author: { login: 'maya-example', user: { id: 'maya', name: 'Maya Lind' } },
  }),
  pull(121, { title: 'Draft the invitation copy', state: 'draft', closing: false }),
  pull(109, { title: 'Add the seat helper', state: 'merged' }),
  pull(97, { title: 'Try a wider preview', state: 'closed' }),
  pull(0, {
    kind: 'branch',
    number: null,
    title: null,
    state: 'active',
    url: 'https://github.com/acme-example/app/tree/feature/invite-copy',
    branch: 'feature/invite-copy',
  }),
];
function Section({
  initial,
  error,
  disabled = false,
}: {
  initial: CodeLink[];
  error?: string;
  disabled?: boolean;
}) {
  const [rows, setRows] = useState(initial);
  const [url, setUrl] = useState<string | null>(null);
  return (
    <section aria-labelledby="pr-heading" className="m-6 flex w-58 flex-col gap-px text-fg">
      <div className="mb-1 flex items-center justify-between">
        <h2 id="pr-heading" className="text-sm font-medium text-fg-3">
          Links
        </h2>
        {/* The "+" menu of the rail's Links opens the field. */}
        <Button
          size="sm"
          disabled={disabled}
          onClick={() => {
            setUrl('');
          }}
        >
          Link pull request
        </Button>
      </div>
      <TaskPullRequestsView
        links={rows}
        disabled={disabled}
        error={error}
        field={{ url, onUrlChange: setUrl }}
        onLink={(url, done) => {
          setRows((previous) => [...previous, pull(200, { url, title: 'Linked by URL' })]);
          done();
        }}
        onUnlink={(link) => {
          setRows((previous) => previous.filter((row) => row.id !== link.id));
        }}
      />
    </section>
  );
}
const meta = {
  title: 'Modules/Tasks/Pull requests',
  render: (args: { initial: CodeLink[]; error?: string; disabled?: boolean }) => (
    <Section {...args} />
  ),
  args: { initial: links },
} satisfies Meta<{ initial: CodeLink[]; error?: string; disabled?: boolean }>;
export default meta;
type Story = StoryObj<typeof meta>;
export const EveryState: Story = {
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    for (const state of ['Open', 'Draft', 'Merged', 'Closed'])
      await expect(canvas.getByText(state)).toBeVisible();
    await expect(canvas.getByText('Maya Lind')).toBeVisible();
    await expect(canvas.getByText('Related')).toBeVisible();
    await expect(canvas.getByText('feature/invite-copy')).toBeVisible();
  },
};
export const Empty: Story = {
  args: { initial: [] },
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    await expect(canvas.queryByRole('list')).toBeNull();
    await userEvent.click(canvas.getByRole('button', { name: 'Link pull request' }));
    await expect(canvas.getByRole('textbox', { name: 'Pull request URL' })).toHaveFocus();
  },
};
export const LinkError: Story = {
  args: { initial: [], error: 'The Wrapt GitHub App cannot see that pull request.' },
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    await userEvent.click(canvas.getByRole('button', { name: 'Link pull request' }));
    await expect(canvas.getByRole('alert')).toHaveTextContent('cannot see that pull request');
  },
};
export const ReadOnly: Story = {
  args: { disabled: true },
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    await expect(canvas.getByRole('button', { name: 'Link pull request' })).toBeDisabled();
  },
};
