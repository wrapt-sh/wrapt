import type { Meta, StoryObj } from '@storybook/react-vite';
import { expect, userEvent, within } from 'storybook/test';
import { useEffect } from 'react';
import { MOCK_USERS } from '@/mocks/fixtures';
import { mockInbox } from '@/mocks/inbox';
import { buildMockTask, mockTasks } from '@/mocks/tasks';
import type { Visit } from '@wrapt/api-client/platform';
import type { InboxItem } from '@/shell/inbox/api';
import type { LaunchControlsProps, LaunchModeSpec } from '@/shell/sdk/manifest';
import { answer, createStoryApi, problem, withQueries } from '@/shell/states/story-support';
import { createFixtureServices } from '@/test/fixtures/services';
import { withShell } from '@/test/with-shell';
import { HomeScreen } from './HomeScreen';

const items = [...(mockInbox.items.get(MOCK_USERS[0]?.user.id ?? '')?.values() ?? [])]
  .filter(
    (item) =>
      item.state === 'open' &&
      ['action_item', 'review_request', 'decision_due', 'alert'].includes(item.class),
  )
  .slice(0, 7);
const hoursAgo = (hours: number) => new Date(Date.now() - hours * 3_600_000).toISOString();
/** Jump back in's visits (HL5), refs of the shell's fixture entities. */
const visits: Visit[] = [
  { ref: 'N-1', visited_at: hoursAgo(1) },
  { ref: 'TH-2', visited_at: hoursAgo(2) },
  { ref: 'M-41', visited_at: hoursAgo(3) },
  { ref: 'T-224', visited_at: hoursAgo(26) },
  { ref: 'L-1', visited_at: hoursAgo(28) },
];
function servicesFor(rows: InboxItem[], recent: Visit[] = []) {
  return createFixtureServices({
    api: createStoryApi({
      'GET /api/v1/inbox/counts': () =>
        answer({
          all: rows.length,
          needs_action: rows.length,
          mentions: 0,
          review: 0,
          done: 0,
          snoozed: 0,
          unread: rows.length,
        }),
      'GET /api/v1/inbox/items': () => answer({ items: rows, next_cursor: null }),
      'POST /api/v1/inbox/items:batchUpdate': () => answer({}),
      'GET /api/v1/me/visits': () => answer({ items: recent }),
      'POST /api/v1/tasks:query': () =>
        answer({
          items: [
            {
              ...buildMockTask(1, 'Prepare the product demo'),
              priority: 'high',
              due_date: '2026-10-19',
            },
          ],
          next_cursor: null,
        }),
      'GET /api/v1/tasks/types': () => answer(mockTasks.types),
    }),
  });
}
const services = servicesFor(items, visits);
const emptyServices = servicesFor([]);
const loadingServices = createFixtureServices({ api: createStoryApi({}) });
const failingServices = createFixtureServices({
  api: createStoryApi({
    'GET /api/v1/inbox/items': () => problem(403, 'forbidden'),
    'GET /api/v1/inbox/counts': () => problem(403, 'forbidden'),
  }),
});

const meta = {
  title: 'Shell/Home',
  component: HomeScreen,
  parameters: { layout: 'fullscreen' },
  decorators: [
    // `main`, as in the app, so the page stands as tall as the frame (home.css).
    (Story) => (
      <div className="flex min-h-screen flex-col bg-bg text-fg">
        <h1 className="border-b border-line px-6 py-3 text-lg font-semibold">Home</h1>
        <main className="flex min-h-0 flex-1 flex-col overflow-clip">
          <Story />
        </main>
      </div>
    ),
  ],
} satisfies Meta<typeof HomeScreen>;
export default meta;
type Story = StoryObj<typeof meta>;

/** Opens the list of a word in a story, as a person does. */
async function openList(canvasElement: HTMLElement, label: string) {
  const view = within(canvasElement);
  const word = await view.findByRole('button', { name: new RegExp(`^${label}`) });
  if (word.getAttribute('aria-expanded') !== 'true') await userEvent.click(word);
  return view.findByRole('region', { name: label });
}

/** A launch mode of a fixture module, so the box shows without the Threads module's data. */
function storyMode(id: string, label: string, priority: number): LaunchModeSpec {
  return {
    id,
    label,
    priority,
    inputLabel: `Describe the work (${label})`,
    placeholder:
      'Describe the work for the agent. Type [[ to bring in a task, deal, note or meeting.',
    useAvailability: () => ({ available: true }),
    Controls: ({ text, setSubmit }: LaunchControlsProps) => {
      useEffect(() => {
        setSubmit({ ready: text.trim() !== '', pending: false, send: () => undefined });
      }, [text, setSubmit]);
      return null;
    },
  };
}
const boxServices = createFixtureServices({
  api: services.api,
  modules: services.registry.modules.map((module) =>
    module.id === 'threads'
      ? { ...module, launch: [storyMode('one', 'Start a thread', 2), storyMode('two', 'Draft', 3)] }
      : module,
  ),
});
/** Home with the box and every list closed (mockup `vHome`, Focus). */
export const Default: Story = {
  decorators: [withQueries(boxServices), withShell({ services: boxServices })],
  play: async ({ canvasElement }) => {
    const view = within(canvasElement);
    await expect(view.getByRole('heading', { level: 2 })).toHaveTextContent(/^Good /);
    const box = await view.findByRole('region', { name: 'Start a thread' });
    await expect(within(box).getByRole('group', { name: 'Mode' })).toBeVisible();
    await expect(within(box).getByRole('button', { name: 'Send' })).toBeDisabled();
    await expect(within(box).getByRole('button', { name: 'Context' })).toBeVisible();
    await expect(
      await view.findByRole('button', { name: `Needs you ${String(items.length)}` }),
    ).toHaveAttribute('aria-expanded', 'false');
    await expect(view.queryByRole('region', { name: 'Needs you' })).toBeNull();
  },
};
/** Needs you opened from its word: five rows, then Show N more and the Inbox link. */
export const NeedsYouOpen: Story = {
  decorators: [withQueries(boxServices), withShell({ services: boxServices })],
  play: async ({ canvasElement }) => {
    const panel = await openList(canvasElement, 'Needs you');
    await expect(await within(panel).findByText(items[0]?.title ?? '')).toBeVisible();
    await expect(within(panel).getAllByRole('listitem')).toHaveLength(Math.min(items.length, 5));
    await expect(within(panel).getByRole('link', { name: /^Inbox/ })).toBeVisible();
  },
};
/** Jump back in opened from its word. */
export const JumpBackInOpen: Story = {
  decorators: [withQueries(boxServices), withShell({ services: boxServices })],
  play: async ({ canvasElement }) => {
    const jump = await openList(canvasElement, 'Jump back in');
    await expect(await within(jump).findAllByRole('link')).toHaveLength(visits.length);
    await expect(within(jump).getByText('Acme positioning v3')).toBeVisible();
  },
};
/** Live now opened from its word, with nothing running in the fixtures. */
export const LiveNowOpen: Story = {
  decorators: [withQueries(boxServices), withShell({ services: boxServices })],
  play: async ({ canvasElement }) => {
    const live = await openList(canvasElement, 'Live now');
    await expect(await within(live).findByText('Nothing is running right now.')).toBeVisible();
  },
};
/** No mode is available (a guest without Ask): Needs you leads, open under the greeting. */
export const WithoutTheBox: Story = {
  decorators: [withQueries(services), withShell({ services })],
  play: async ({ canvasElement }) => {
    const view = within(canvasElement);
    const panel = await view.findByRole('region', { name: 'Needs you' });
    await expect(await within(panel).findByText(items[0]?.title ?? '')).toBeVisible();
    await expect(view.queryByRole('textbox')).toBeNull();
  },
};
export const Empty: Story = {
  decorators: [withQueries(emptyServices), withShell({ services: emptyServices })],
  play: async ({ canvasElement }) => {
    const panel = await within(canvasElement).findByRole('region', { name: 'Needs you' });
    await expect(await within(panel).findByText('Nothing needs you.')).toBeVisible();
    const jump = await openList(canvasElement, 'Jump back in');
    await expect(await within(jump).findByText('Items you open will show here.')).toBeVisible();
  },
};
export const Loading: Story = {
  decorators: [withQueries(loadingServices), withShell({ services: loadingServices })],
  play: async ({ canvasElement }) => {
    const needs = await within(canvasElement).findByRole('region', { name: 'Needs you' });
    await expect(await within(needs).findByRole('status')).toHaveTextContent('Loading items');
  },
};
export const LoadFailed: Story = {
  decorators: [withQueries(failingServices), withShell({ services: failingServices })],
  play: async ({ canvasElement }) => {
    await expect(await within(canvasElement).findByRole('alert')).toHaveTextContent(
      "Couldn't load items",
    );
  },
};
