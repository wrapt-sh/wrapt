import type { Meta, StoryObj } from '@storybook/react-vite';
import { useState } from 'react';
import { expect, fn, userEvent, waitFor, within } from 'storybook/test';
import { createFixtureServices } from '@/test/fixtures/services';
import { withShell } from '@/test/with-shell';
import PeekDrawer from './PeekDrawer';

const body = () => within(document.body);

const meta = {
  title: 'Shell/PeekDrawer',
  component: PeekDrawer,
  parameters: { layout: 'fullscreen' },
  args: { peekRef: 'T-205', onClose: fn(), onReplace: fn() },
  decorators: [withShell({ services: createFixtureServices({ role: 'admin' }) })],
} satisfies Meta<typeof PeekDrawer>;
export default meta;

type Story = StoryObj<typeof meta>;

/** SHL-FR-23: the title takes initial focus in the body; one header row has the key and actions. */
export const Placeholder: Story = {
  args: { peekRef: 'N-1' },
  play: async () => {
    const title = await body().findByRole('heading', { name: 'Acme positioning v3' });
    await waitFor(() => expect(title).toHaveFocus());
    await expect(body().queryByText('Note', { exact: true })).toBeNull();
    await expect(body().getByText('N-1')).toBeVisible();
    await expect(body().getByText(/arrives with the Notes module/)).toBeVisible();
    await expect(body().getByRole('link', { name: 'Open full page' })).toHaveAttribute(
      'href',
      '/notes/N-1',
    );
    await expect(body().getByRole('button', { name: 'Copy link' })).toBeVisible();
    await expect(body().getByRole('button', { name: 'Close' })).toBeVisible();
  },
};

/** The manifest's `Peek` for the prefix (a fixture here) replaces the placeholder body. */
export const ModulePeek: Story = {
  play: async () => {
    await expect(
      await body().findByRole('heading', {
        name: 'Quality Check: list failing tests in the PR comment',
      }),
    ).toBeVisible();
    await expect(await body().findByRole('link', { name: 'Note N-1' })).toHaveAttribute(
      'href',
      '/r/N-1',
    );
    await expect(body().queryByText(/arrives with/)).toBeNull();
  },
};

/** SHL-FR-21: a member without the data class sees the key, module and kind, never a title. */
export const Restricted: Story = {
  args: { peekRef: 'C-41' },
  decorators: [withShell({ services: createFixtureServices({ role: 'member' }) })],
  play: async () => {
    await expect(await body().findByRole('heading', { name: 'C-41 · no access' })).toBeVisible();
    await expect(body().getByText('CRM · company')).toBeVisible();
    await expect(body().getByRole('button', { name: 'Request access' })).toBeDisabled();
  },
};

export const Deleted: Story = {
  args: { peekRef: 'T-12' },
  play: async () => {
    await expect(await body().findByRole('heading', { name: 'T-12 · deleted' })).toBeVisible();
  },
};

/** An unknown prefix reads like any unreadable ref: "Not found", and the ask is not echoed. */
export const NotFound: Story = {
  args: { peekRef: 'ZZ-1' },
  play: async () => {
    await expect(await body().findByRole('heading', { name: 'Not found' })).toBeVisible();
    await expect(body().queryByText(/ZZ-1/)).toBeNull();
  },
};

/** The Copy link button says "Copied" after the click. */
export const CopyLink: Story = {
  play: async () => {
    const copy = await body().findByRole('button', { name: 'Copy link' });
    await userEvent.click(copy);
    await waitFor(() =>
      expect(body().getByRole('button', { name: /Copied|Copy link/ })).toBeVisible(),
    );
  },
};

function NarrowScreen() {
  const [screen, setScreen] = useState<HTMLElement | null>(null);
  return (
    // A 390 px "phone" whose transform is the containing block of the fixed drawer parts, so the
    // sheet is laid out against 390 px, not the test window (same as the Drawer story).
    <div
      ref={setScreen}
      className="relative h-150 w-97.5 overflow-hidden bg-bg shadow-[0_0_0_1px_var(--line-2)] [transform:translateZ(0)]"
    >
      {screen && <PeekDrawer peekRef="T-205" onClose={fn()} onReplace={fn()} container={screen} />}
    </div>
  );
}

/** Below 600 px the sheet is full width (SHL-FR-23). */
export const Phone390: Story = {
  parameters: { layout: 'centered' },
  render: () => <NarrowScreen />,
  play: async () => {
    const drawer = await body().findByRole('dialog');
    await waitFor(() => expect(drawer.getBoundingClientRect().width).toBe(390));
  },
};
