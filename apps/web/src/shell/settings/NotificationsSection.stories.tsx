import type { Meta, StoryObj } from '@storybook/react-vite';
import type { PreferencesPatchBody } from '@wrapt/api-client/platform';
import { expect, screen, userEvent, waitFor, within } from 'storybook/test';
import {
  createApiFromRequest,
  type HttpMethod,
  type PlatformPath,
  type RequestOptions,
} from '@/data/api';
import { setPushBrowser, type PushBrowser } from '@/data/push-browser';
import { defaultPreferences, MOCK_VAPID_KEY } from '@/mocks/state';
import { answer, createStoryApi, problem, withQueries } from '@/shell/states/story-support';
import { createFixtureServices } from '@/test/fixtures/services';
import { withShell } from '@/test/with-shell';
import { NotificationsSection } from './NotificationsSection';

const preferences = defaultPreferences({
  version: 3,
  notifications: { assignment: { email_immediate: true }, mention: { email_immediate: false } },
});
let saved = structuredClone(preferences);
const services = createFixtureServices({
  api: createApiFromRequest(
    <T,>(method: HttpMethod, path: PlatformPath, options?: RequestOptions) => {
      if (path === '/api/v1/me/push-config')
        return Promise.resolve(
          answer({ vapid_public_key: MOCK_VAPID_KEY, enabled: false, title: 'generic' } as T),
        );
      if (path !== '/api/v1/me/preferences') return Promise.resolve(problem(404, 'not_found'));
      if (method === 'GET') return Promise.resolve(answer(structuredClone(saved) as T));
      const body = options?.body as PreferencesPatchBody;
      const result = structuredClone(saved);
      for (const [kind, channels] of Object.entries(body.notifications ?? {})) {
        let channelChoices = { ...result.notifications[kind] };
        for (const [channel, enabled] of Object.entries(channels)) {
          if (enabled === null)
            channelChoices = Object.fromEntries(
              Object.entries(channelChoices).filter(([name]) => name !== channel),
            );
          else channelChoices[channel] = enabled;
        }
        result.notifications[kind] = channelChoices;
      }
      result.version++;
      saved = result;
      return Promise.resolve(answer(result as T));
    },
  ),
});
const loadingServices = createFixtureServices({ api: createStoryApi({}) });
const failingServices = createFixtureServices({
  api: createStoryApi({ 'GET /api/v1/me/preferences': () => problem(403, 'forbidden') }),
});

const meta = {
  title: 'Shell/Settings/Notifications',
  component: NotificationsSection,
  parameters: { layout: 'padded' },
} satisfies Meta<typeof NotificationsSection>;
export default meta;
type Story = StoryObj<typeof meta>;

export const Default: Story = {
  beforeEach: () => {
    saved = structuredClone(preferences);
  },
  decorators: [withQueries(services), withShell({ services, url: '/settings/notifications' })],
  play: async ({ canvasElement }) => {
    const view = within(canvasElement);
    await expect(
      await view.findByRole('combobox', { name: 'Email for Assignments' }),
    ).toHaveTextContent('On');
    await expect(view.getByRole('combobox', { name: 'Email for Mentions' })).toHaveTextContent(
      'Off',
    );
    await expect(view.getByRole('combobox', { name: 'Email for Alerts' })).toHaveTextContent(
      'Default',
    );
    await userEvent.click(view.getByRole('combobox', { name: 'Email for Alerts' }));
    await userEvent.click(await screen.findByRole('option', { name: 'On' }));
    await expect(view.getByRole('combobox', { name: 'Email for Alerts' })).toHaveTextContent('On');
  },
};
const blockedBrowser: PushBrowser = {
  supported: () => true,
  isIos: () => false,
  isStandalone: () => false,
  permission: () => 'denied',
  requestPermission: () => Promise.resolve('denied'),
  current: () => Promise.resolve(null),
  subscribe: () => Promise.reject(new Error('blocked')),
  unsubscribe: () => Promise.resolve(),
  userAgent: () => 'Firefox on Linux',
};
export const PushBlocked: Story = {
  beforeEach: () => {
    saved = structuredClone(preferences);
    setPushBrowser(blockedBrowser);
    return () => {
      setPushBrowser();
    };
  },
  decorators: [withQueries(services), withShell({ services, url: '/settings/notifications' })],
  play: async ({ canvasElement }) => {
    await expect(
      await within(canvasElement).findByText(/Blocked in browser settings/),
    ).toBeVisible();
  },
};
export const EmailLink: Story = {
  beforeEach: () => {
    saved = structuredClone(preferences);
  },
  decorators: [
    withQueries(services),
    withShell({
      services,
      url: '/settings/notifications?type=comments.mention&channel=email_immediate',
    }),
  ],
  play: async ({ canvasElement }) => {
    const view = within(canvasElement);
    const row = await view.findByRole('row', { name: /This notification: Comment mention/ });
    await expect(row).toHaveAttribute('aria-current', 'true');
    await expect(row).toHaveClass('bg-selected');
    const email = within(row).getByRole('combobox', {
      name: 'Email for This notification: Comment mention',
    });
    await waitFor(() => expect(email).toHaveFocus());
    await userEvent.click(email);
    await userEvent.click(await screen.findByRole('option', { name: 'Off' }));
    await expect(email).toHaveTextContent('Off');
  },
};
export const Loading: Story = {
  decorators: [
    withQueries(loadingServices),
    withShell({ services: loadingServices, url: '/settings/notifications' }),
  ],
  play: async ({ canvasElement }) => {
    await expect(await within(canvasElement).findByRole('status')).toHaveTextContent(
      'Loading notification preferences',
    );
  },
};
export const LoadFailed: Story = {
  decorators: [
    withQueries(failingServices),
    withShell({ services: failingServices, url: '/settings/notifications' }),
  ],
  play: async ({ canvasElement }) => {
    await expect(await within(canvasElement).findByRole('alert')).toHaveTextContent(
      "Couldn't load your notification preferences",
    );
  },
};
