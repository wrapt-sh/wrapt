import type { Meta, StoryObj } from '@storybook/react-vite';
import { expect, within } from 'storybook/test';
import { withShell } from '@/test/with-shell';
import { RefStateView } from './RefStateView';
import { unavailableRef, type ResolvedRef } from './types';

const base: ResolvedRef = {
  ref: 'T-205',
  canonical_ref: 'T-205',
  id: 'T-205',
  module: 'tasks',
  entity_type: 'task',
  title: 'Quality Check: list failing tests in the PR comment',
  chip_state: 'doing',
  state: 'active',
  url: null,
};

const meta = {
  title: 'Shell/RefStateView',
  component: RefStateView,
  decorators: [withShell()],
} satisfies Meta<typeof RefStateView>;
export default meta;

type Story = StoryObj<typeof meta>;

/** SHL-FR-21: `restricted` shows the key, module and kind, never a title. */
export const Restricted: Story = {
  args: {
    resolved: {
      ...base,
      ref: 'C-41',
      canonical_ref: 'C-41',
      module: 'crm',
      entity_type: 'company',
      title: null,
      state: 'restricted',
    },
  },
  play: async ({ canvasElement }) => {
    const c = within(canvasElement);
    await expect(c.getByRole('heading', { name: 'C-41 · no access' })).toBeVisible();
    await expect(c.getByText('CRM · company')).toBeVisible();
    await expect(c.getByRole('button', { name: 'Request access' })).toBeDisabled();
    await expect(c.queryByText('Kestrel Robotics')).toBeNull();
  },
};

/** SHL-FR-21: `deleted` shows "T-12 · deleted"; Restore only when the response allows it. */
export const DeletedRestorable: Story = {
  args: {
    resolved: { ...base, ref: 'T-12', title: null, state: 'deleted', can_restore: true },
  },
  play: async ({ canvasElement }) => {
    const c = within(canvasElement);
    await expect(c.getByRole('heading', { name: 'T-12 · deleted' })).toBeVisible();
    await expect(c.getByRole('button', { name: 'Restore' })).toBeDisabled();
  },
};

export const DeletedNotRestorable: Story = {
  args: {
    resolved: { ...base, ref: 'T-12', title: null, state: 'deleted', can_restore: false },
  },
  play: async ({ canvasElement }) => {
    const c = within(canvasElement);
    await expect(c.getByRole('heading', { name: 'T-12 · deleted' })).toBeVisible();
    await expect(c.queryByRole('button', { name: 'Restore' })).toBeNull();
  },
};

/** SHL-FR-21: `unavailable` and invalid refs read the same. No ref, no title. */
export const NotFound: Story = {
  args: { resolved: unavailableRef('C-99999') },
  play: async ({ canvasElement }) => {
    const c = within(canvasElement);
    await expect(c.getByRole('heading', { name: 'Not found' })).toBeVisible();
    await expect(c.queryByText(/C-99999/)).toBeNull();
    await expect(c.getByRole('link', { name: 'Go to Home' })).toBeVisible();
  },
};

/** An active entity the shell may not open (no page, or an unsafe url): its title and key. */
export const ActiveWithoutPage: Story = {
  args: { resolved: base },
  play: async ({ canvasElement }) => {
    const c = within(canvasElement);
    await expect(c.getByRole('heading', { name: base.title ?? '' })).toBeVisible();
    await expect(c.getByText(/T-205 · Tasks · task/)).toBeVisible();
  },
};

export const Archived: Story = {
  args: { resolved: { ...base, state: 'archived' } },
  play: async ({ canvasElement }) => {
    await expect(within(canvasElement).getByText(/archived/)).toBeVisible();
  },
};

/** As a peek or palette row: a lower heading level. */
export const AsSection: Story = {
  args: { resolved: unavailableRef('X-1'), level: 2 },
  play: async ({ canvasElement }) => {
    await expect(
      within(canvasElement).getByRole('heading', { level: 2, name: 'Not found' }),
    ).toBeVisible();
  },
};
