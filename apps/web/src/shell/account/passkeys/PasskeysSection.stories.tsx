import type { Meta, StoryObj } from '@storybook/react-vite';
import { expect, within } from 'storybook/test';
import { initialPasskeys } from '@/mocks/state';
import { withQueries } from '@/shell/states/story-support';
import { createFixtureServices } from '@/test/fixtures/services';
import { withShell } from '@/test/with-shell';
import { PasskeysSection, passkeysQuery } from './PasskeysSection';
import type { PasskeyList } from './passkey-api';

const meta = {
  title: 'Shell/Settings/Passkeys',
  component: PasskeysSection,
  parameters: { layout: 'padded' },
} satisfies Meta<typeof PasskeysSection>;
export default meta;

type Story = StoryObj<typeof meta>;

const services = createFixtureServices({ role: 'member' });
const seeded = (list: PasskeyList) =>
  withQueries(services, (client) => {
    client.setQueryData(passkeysQuery(services.api).queryKey, list);
  });

const base = initialPasskeys();

/** Names and dates, never ids. */
export const Several: Story = {
  decorators: [seeded(base), withShell({ services, url: '/settings/passkeys' })],
  play: async ({ canvasElement }) => {
    const view = within(canvasElement);
    await expect(await view.findByText('MacBook Touch ID')).toBeVisible();
    await expect(view.getByText('Added 8 Nov 2026 · Last used Never')).toBeVisible();
  },
};

/** Nothing yet: the empty state with Add a passkey. */
export const Empty: Story = {
  decorators: [seeded({ ...base, items: [] }), withShell({ services, url: '/settings/passkeys' })],
  play: async ({ canvasElement }) => {
    await expect(await within(canvasElement).findByText(/You have no passkeys yet/)).toBeVisible();
  },
};

/** Method off: the kept passkeys stay listed and removable, without Add. */
export const MethodOff: Story = {
  decorators: [
    seeded({ ...base, enabled: false }),
    withShell({ services, url: '/settings/passkeys' }),
  ],
  play: async ({ canvasElement }) => {
    await expect(
      await within(canvasElement).findByText(/Passkey sign-in is turned off/),
    ).toBeVisible();
  },
};
