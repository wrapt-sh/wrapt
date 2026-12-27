import type { Page, SessionSummary } from '@wrapt/api-client/platform';
import type { Meta, StoryObj } from '@storybook/react-vite';
import { expect, screen, userEvent, within } from 'storybook/test';
import { initialSessions } from '@/mocks/fixtures';
import { createStoryApi, problem, withQueries } from '@/shell/states/story-support';
import { createFixtureServices } from '@/test/fixtures/services';
import { withShell } from '@/test/with-shell';
import { sessionsQuery } from './queries';
import { SessionsSection } from './SessionsSection';

const meta = {
  title: 'Shell/Settings/Sessions',
  component: SessionsSection,
  parameters: { layout: 'padded' },
} satisfies Meta<typeof SessionsSection>;
export default meta;

type Story = StoryObj<typeof meta>;

const services = createFixtureServices({ role: 'member' });
const seeded = (items: SessionSummary[]) =>
  withQueries(services, (client) => {
    const page: Page<SessionSummary> = { items, next_cursor: null };
    client.setQueryData(sessionsQuery(services.api).queryKey, page);
  });

/** Device from the user agent, sign-in method, created, last active, and "This device". */
export const List: Story = {
  decorators: [
    seeded(initialSessions('0192f3a0-0000-7000-8000-0000000000a1')),
    withShell({ services, url: '/settings/sessions' }),
  ],
  play: async ({ canvasElement }) => {
    const view = within(canvasElement);
    await expect(await view.findByText('Chrome on macOS')).toBeVisible();
    await expect(view.getByText('Safari on iOS')).toBeVisible();
    await expect(view.getByText('This device')).toBeVisible();
  },
};

/** Revoke asks first. */
export const ConfirmRevoke: Story = {
  decorators: [
    seeded(initialSessions('0192f3a0-0000-7000-8000-0000000000a1')),
    withShell({ services, url: '/settings/sessions' }),
  ],
  play: async ({ canvasElement }) => {
    await userEvent.click(
      await within(canvasElement).findByRole('button', { name: 'Revoke Safari on iOS' }),
    );
    const dialog = await screen.findByRole('dialog', { name: 'Revoke this session?' });
    await expect(
      within(dialog).getByRole('button', { name: 'Revoke session' }),
    ).toBeInTheDocument();
  },
};

export const Empty: Story = {
  decorators: [seeded([]), withShell({ services, url: '/settings/sessions' })],
  play: async ({ canvasElement }) => {
    await expect(await within(canvasElement).findByText('No sessions')).toBeVisible();
  },
};

const failing = createFixtureServices({
  role: 'member',
  api: createStoryApi({ 'GET /api/v1/me/sessions': () => problem(500, 'internal') }),
});

export const LoadFailed: Story = {
  decorators: [withQueries(failing), withShell({ services: failing, url: '/settings/sessions' })],
  play: async ({ canvasElement }) => {
    const view = within(canvasElement);
    await expect(await view.findByText("Couldn't load your sessions")).toBeVisible();
    await expect(view.getByRole('button', { name: 'Retry' })).toBeVisible();
  },
};
