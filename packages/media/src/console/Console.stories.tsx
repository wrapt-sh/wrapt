import type { Meta, StoryObj } from '@storybook/react-vite';
import { useEffect, useState } from 'react';
import { AgentMark } from '@wrapt/ui';
import { expect, userEvent, waitFor, within } from 'storybook/test';
import { Console } from './Console';
import { connectCommand } from './connect-command';
import { createDemoGateway, type DemoScenario } from '../test/demo-gateway';

function Demo({ scenario }: { scenario: DemoScenario }) {
  const [gateway] = useState(() => createDemoGateway(scenario));
  useEffect(
    () => () => {
      gateway.dispose();
    },
    [gateway],
  );
  return (
    <Console
      threadKey="TH-1"
      connectCommand={connectCommand('TH-1')}
      getTicket={gateway.getTicket}
      screenReaderMode
      agentLabel="Claude Code"
      agentIcon={<AgentMark agent="claude" label="Claude Code" size="sm" />}
    />
  );
}

const meta = {
  title: 'Media/Console',
  component: Console,
  args: { threadKey: 'TH-1' },
  decorators: [
    (Story) => (
      <div
        style={{
          display: 'flex',
          flexDirection: 'column',
          width: 820,
          height: 480,
          maxWidth: 'calc(100vw - 32px)',
          padding: 16,
        }}
      >
        <Story />
      </div>
    ),
  ],
} satisfies Meta<typeof Console>;
export default meta;
type Story = StoryObj<typeof meta>;

export const Mockup: Story = {
  render: () => <Demo scenario="mockup" />,
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    await expect(canvas.getByText('wrapt thread ssh TH-1')).toBeVisible();
    await waitFor(
      async () => {
        await expect(
          canvas.getByLabelText('Terminal').querySelector('.xterm-accessibility'),
        ).toHaveTextContent('Update(internal/gate/comment.go)');
      },
      { timeout: 5000 },
    );
    // One tab by default: the agent's (OS5c-3 D3).
    await expect(canvas.getByRole('tab', { name: 'Claude Code' })).toHaveAttribute(
      'aria-selected',
      'true',
    );
    await expect(canvas.getAllByRole('tab')).toHaveLength(1);
  },
};
/** The owner's bar (mockup `cnBar`): two shells and a failed setup; "+" opens Shell 3 and shows it. */
export const Tabs: Story = {
  render: () => <Demo scenario="interactive" />,
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    await expect(await canvas.findByRole('tab', { name: 'Shell 2' })).toBeVisible();
    await expect(canvas.getByRole('tab', { name: 'Setup failed' })).toBeVisible();
    await expect(canvas.getByRole('img', { name: '@maya: read-only' })).toBeVisible();
    await expect(
      canvas.getByRole('img', { name: '@mo: can type; the terminal has their window size' }),
    ).toBeVisible();
    await expect(canvas.queryByText(/Driver|Sized by/)).toBeNull();
    await userEvent.click(canvas.getByRole('button', { name: 'New shell tab' }));
    await waitFor(async () => {
      await expect(canvas.getByRole('tab', { name: 'Shell 3' })).toHaveAttribute(
        'aria-selected',
        'true',
      );
    });
  },
};
/** Anyone but the owner: Read-only, and neither "+" nor the x. */
export const ReadOnly: Story = {
  render: () => <Demo scenario="read-only" />,
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    await expect(await canvas.findByText('Read-only')).toBeVisible();
    await expect(await canvas.findByRole('tab', { name: 'Shell 2' })).toBeVisible();
    await expect(canvas.queryByRole('button', { name: 'New shell tab' })).toBeNull();
  },
};
export const Reconnecting: Story = {
  render: () => <Demo scenario="reconnecting" />,
  play: async ({ canvasElement }) => {
    await expect(await within(canvasElement).findByText('Reconnecting…')).toBeVisible();
  },
};
export const ConnectionLost: Story = {
  render: () => <Demo scenario="lost" />,
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    await expect(
      await canvas.findByText('Console connection lost; the agent keeps working'),
    ).toBeVisible();
    await expect(canvas.getByRole('button', { name: 'Retry' })).toBeVisible();
  },
};
export const CatchingUp: Story = {
  render: () => <Demo scenario="catching-up" />,
  play: async ({ canvasElement }) => {
    await expect(await within(canvasElement).findByText('Catching up')).toBeVisible();
  },
};
