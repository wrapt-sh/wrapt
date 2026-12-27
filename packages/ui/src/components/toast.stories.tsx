import type { Meta, StoryObj } from '@storybook/react-vite';
import { useState } from 'react';
import { expect, fn, userEvent, waitFor, within } from 'storybook/test';
import { Button } from './button';
import { Toaster, useToast } from './toast';

function Adder({ unsolicited = false }: { unsolicited?: boolean }) {
  const toast = useToast();
  const [note, setNote] = useState('');
  return (
    <div className="flex flex-col items-start gap-2">
      <Button
        onClick={() => {
          const result = toast.add({
            title: 'Task saved',
            description: 'T-142 was updated.',
            unsolicited,
          });
          setNote(result.ok ? 'shown' : result.reason);
        }}
      >
        Add toast
      </Button>
      <p role="status" className="text-sm text-fg-2">
        {note}
      </p>
    </div>
  );
}

const meta: Meta = {
  title: 'Components/Toast',
  parameters: { layout: 'fullscreen' },
  decorators: [
    (Story) => (
      // timeout 0: toasts stay until dismissed, so the story can end with one visible.
      <Toaster timeout={0}>
        <div className="p-4">
          <Story />
        </div>
      </Toaster>
    ),
  ],
  render: () => <Adder />,
};
export default meta;
type Story = StoryObj;

/** Added toasts appear in a polite live region and can be dismissed. */
export const Interaction: Story = {
  play: async ({ canvasElement }) => {
    const body = within(document.body);
    const add = within(canvasElement).getByRole('button', { name: 'Add toast' });
    await userEvent.click(add);
    const region = await body.findByRole('region', { name: /notifications/i });
    await expect(region).toHaveAttribute('aria-live', 'polite');
    await waitFor(() => expect(within(region).getByText('Task saved')).toBeVisible());
    // Base UI hides Dismiss from assistive tech until the stack is hovered or focused.
    await userEvent.click(within(region).getByLabelText('Dismiss'));
    await waitFor(() => expect(within(region).queryByText('Task saved')).toBeNull());
  },
};

/** Left open so axe audits the toast. */
export const Open: Story = {
  play: async ({ canvasElement }) => {
    await userEvent.click(within(canvasElement).getByRole('button', { name: 'Add toast' }));
    const toast = await within(document.body).findByText('Task saved');
    await waitFor(() => expect(toast).toBeVisible());
  },
};

function StackDemo({ onAction }: { onAction: () => void }) {
  const toast = useToast();
  const [rateLimited, setRateLimited] = useState('');
  return (
    <div className="flex flex-col items-start gap-2">
      <Button
        onClick={() => {
          toast.add({ title: 'Build finished' });
          toast.add({
            title: 'Meeting summary ready',
            description: 'M-88 has a summary and 3 action items.',
          });
          toast.add({ title: 'Task archived', action: { label: 'Undo', onClick: onAction } });
          const first = toast.add({ title: 'Agent finished a loop run', unsolicited: true });
          const second = toast.add({ title: 'Another loop run finished', unsolicited: true });
          setRateLimited(first.ok && !second.ok ? second.reason : 'unexpected');
        }}
      >
        Add stack
      </Button>
      <p role="status" className="text-sm text-fg-2">
        {rateLimited}
      </p>
    </div>
  );
}

/** A stack of three, with an action and a description, and a second unsolicited toast refused. */
export const States: Story = {
  args: {},
  render: () => <StackDemo onAction={fn()} />,
  play: async ({ canvasElement }) => {
    const body = within(document.body);
    await userEvent.click(within(canvasElement).getByRole('button', { name: 'Add stack' }));
    await body.findByText('Build finished');
    await waitFor(() =>
      expect(body.getByText('M-88 has a summary and 3 action items.')).toBeVisible(),
    );
    await expect(body.getByRole('button', { name: 'Undo' })).toBeInTheDocument();
    await expect(body.getByText('Agent finished a loop run')).toBeInTheDocument();
    await expect(body.queryByText('Another loop run finished')).toBeNull();
    await expect(within(canvasElement).getByRole('status')).toHaveTextContent('rate-limited');
  },
};
