import type { Meta, StoryObj } from '@storybook/react-vite';
import { expect, within } from 'storybook/test';
import { withMeetingsWorld } from './story-world';

/* The Meetings screens over the mock Meetings world (fictional data): the real route tree. */

const meta = {
  title: 'Meetings/Screens',
  parameters: { layout: 'fullscreen' },
} satisfies Meta;
export default meta;

type Story = StoryObj<typeof meta>;

const body = () => within(document.body);
const heading = (name: string | RegExp) => body().findByRole('heading', { level: 2, name });

/** Calls with the default meeting open: the list, Summary with chapters and topics, the rail. */
export const CallsSummary: Story = {
  decorators: [withMeetingsWorld('/meetings')],
  play: async () => {
    await expect(await heading(/./)).toBeVisible();
    await expect(await body().findByRole('region', { name: 'Calls' })).toBeVisible();
    await expect(
      await body().findByRole('complementary', { name: 'Meeting details' }),
    ).toBeVisible();
  },
};

/** The list rows: a private call with its lock and a skipped one with the reason pill. */
export const CallRows: Story = {
  decorators: [withMeetingsWorld('/meetings')],
  play: async () => {
    const list = within(await body().findByRole('region', { name: 'Calls' }));
    const priv = await list.findByRole('link', { name: /Maya and Tom/ });
    await expect(within(priv).getByRole('img', { name: 'Private meeting' })).toBeVisible();
    const skipped = list.getByRole('link', { name: /Vendor negotiation prep/ });
    await expect(within(skipped).getByText('Not imported')).toBeVisible();
  },
};

/** A search hit: the row carries the moment and the line, the matches are marked. */
export const SearchHit: Story = {
  decorators: [withMeetingsWorld('/meetings?q=pricing')],
  play: async () => {
    const list = within(await body().findByRole('region', { name: 'Calls' }));
    await expect(await list.findByRole('link', { name: /Growth sync/ })).toBeVisible();
  },
};

/** The Summary of a call: the Granola summary, topics and chapters, tabs with counts. */
export const Summary: Story = {
  decorators: [withMeetingsWorld('/meetings/M-41')],
  play: async () => {
    await expect(await heading('Growth sync')).toBeVisible();
    await expect(await body().findByRole('tablist', { name: 'Meeting' })).toBeVisible();
  },
};

/** The insights of the call failed: the state comes first, with Retry. */
export const InsightsFailed: Story = {
  decorators: [withMeetingsWorld('/meetings/M-46')],
  play: async () => {
    await expect(await heading(/Larkspur Bank/)).toBeVisible();
    await expect(await body().findByRole('button', { name: /Retry/ })).toBeVisible();
  },
};

/** A private call whose summary waits for the EU route. */
export const WaitingForEuRoute: Story = {
  decorators: [withMeetingsWorld('/meetings/M-42')],
  play: async () => {
    await expect(await heading(/Maya and Tom/)).toBeVisible();
    await expect(
      await body().findByText('Insights are not generated for private meetings yet'),
    ).toBeVisible();
  },
};

/** The transcript with the speakers, and a current line from `?t=`. */
export const TranscriptCurrentLine: Story = {
  decorators: [withMeetingsWorld('/meetings/M-41?tab=transcript&t=70')],
  play: async () => {
    await expect(await body().findByRole('tabpanel')).toBeVisible();
    await expect(await body().findByRole('searchbox')).toBeVisible();
  },
};

/** The transcript with a find: the matching lines are marked and counted. */
export const TranscriptFind: Story = {
  decorators: [withMeetingsWorld('/meetings/M-41?tab=transcript&q=webinar')],
  play: async () => {
    await expect((await body().findAllByText(/webinar/i)).length).toBeGreaterThan(0);
  },
};

/** The Action items tab: suggested, accepted and dismissed items and the other side's. */
export const MeetingActionItems: Story = {
  decorators: [withMeetingsWorld('/meetings/M-41?tab=actions')],
  play: async () => {
    const list = await body().findByRole('list', { name: 'Action items' });
    await expect(list).toBeVisible();
    await expect(within(list).getAllByRole('listitem').length).toBeGreaterThan(2);
  },
};

/** The Action items sub-tab: every recorded call's items, "Mine" by default. */
export const ActionItemsMine: Story = {
  decorators: [withMeetingsWorld('/meetings/actions')],
  play: async () => {
    await expect(
      await body().findByRole('region', { name: 'Action items from recorded calls' }),
    ).toBeVisible();
  },
};

/** The same table for everyone. */
export const ActionItemsEveryone: Story = {
  decorators: [withMeetingsWorld('/meetings/actions?owner=all')],
  play: async () => {
    await expect(await body().findByRole('table')).toBeVisible();
  },
};

/** The Recorder sub-tab as an admin: connections, next meetings, imports and rules. */
export const RecorderAdmin: Story = {
  decorators: [withMeetingsWorld('/meetings/recorder')],
  play: async () => {
    await expect(await body().findByRole('heading', { name: /Connected/ })).toBeVisible();
  },
};

/** The Recorder sub-tab as a member. */
export const RecorderMember: Story = {
  decorators: [withMeetingsWorld('/meetings/recorder', { user: 1 })],
  play: async () => {
    await expect(await body().findByRole('heading', { name: /Connected/ })).toBeVisible();
  },
};
