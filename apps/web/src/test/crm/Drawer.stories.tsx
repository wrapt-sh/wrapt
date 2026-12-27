import type { Meta, StoryObj } from '@storybook/react-vite';
import { expect, userEvent, waitFor, within } from 'storybook/test';
import { mockCrm } from '@/mocks/crm';
import { addMockLoopProposal } from '@/mocks/review';
import { withDrawerWorld } from './drawer-world';

/* The company drawer (`?peek=C-n`, `?peek=D-n`) over the mock CRM world (fictional data). */

const meta = {
  title: 'CRM/Company drawer',
  parameters: { layout: 'fullscreen' },
} satisfies Meta;
export default meta;

type Story = StoryObj<typeof meta>;

const body = () => within(document.body);
const drawer = async (name: string) => within(await body().findByRole('dialog', { name }));

/** Kestrel Robotics: the mockup's sections, the loop line, the deal value and the next action. */
export const Drawer: Story = {
  decorators: [
    withDrawerWorld('/crm?peek=C-1', {
      setup: () => addMockLoopProposal(40, { target_ref: 'C-1' }),
    }),
  ],
  play: async () => {
    const d = await drawer('Kestrel Robotics');
    await expect(await d.findByRole('heading', { name: 'Kestrel Robotics' })).toBeVisible();
    await expect(await d.findByText('Profile filled in by', { exact: false })).toBeVisible();
    await expect(await d.findByRole('link', { name: '1 to review' })).toBeVisible();
    await expect(await d.findByRole('region', { name: 'Deal value' })).toBeVisible();
    await expect(await d.findByRole('button', { name: /^Next action: / })).toBeVisible();
    await expect(await d.findByRole('link', { name: 'Jonas Weber' })).toBeVisible();
    await expect(d.getByText('No calls yet.', { exact: false })).toBeVisible();
  },
};

/** A paying company: the Revenue section, the signals, the Workspace row and "Existing customer: Yes". */
export const RevenueAndSignals: Story = {
  decorators: [withDrawerWorld('/crm?peek=C-8')],
  play: async () => {
    const d = await drawer('Northwind Logistics');
    await expect(await d.findByRole('region', { name: 'Revenue' })).toBeVisible();
    await expect(await d.findByText('$1,440 MRR')).toBeVisible();
    await expect(await d.findByText('Workspace')).toBeVisible();
    await expect(await d.findByText(/^· 31 weekly active users$/)).toBeVisible();
    await expect(d.getAllByText('New').length).toBeGreaterThan(0);
  },
};

/** Without the revenue class the section is a single faint line. */
export const RevenueHidden: Story = {
  decorators: [withDrawerWorld('/crm?peek=C-11', { user: 1 })],
  play: async () => {
    const d = await drawer('Pinecrest Games');
    await expect(await d.findByText('Revenue hidden')).toBeVisible();
  },
};

/** No signals yet: the mockup's empty text. */
export const NoSignals: Story = {
  decorators: [withDrawerWorld('/crm?peek=C-4')],
  play: async () => {
    const d = await drawer('Brightline Health');
    await expect(
      await d.findByText(/^No signals yet\. Web visits and product usage/),
    ).toBeVisible();
  },
};

/** The profile with a provenance marker opened: who wrote the value and when. */
export const Profile: Story = {
  decorators: [withDrawerWorld('/crm?peek=C-1')],
  play: async () => {
    const d = await drawer('Kestrel Robotics');
    const marker = await d.findByRole('button', { name: 'Source of Seats' });
    await userEvent.hover(marker);
    await expect(await body().findByRole('tooltip')).toHaveTextContent(/Filled in by/);
  },
};

/** The Next action property: one list of kinds and days in a popover. */
export const NextAction: Story = {
  decorators: [withDrawerWorld('/crm?peek=C-2')],
  play: async () => {
    const d = await drawer('Tessellate AI');
    await userEvent.click(await d.findByRole('button', { name: 'Next action: Set next action' }));
    // The popover fades in: the option is there at once and visible a moment later.
    const option = await body().findByRole('option', { name: 'Meeting · Tomorrow' });
    await waitFor(async () => {
      await expect(option).toBeVisible();
    });
  },
};

/** A lost deal opens with its outcome, the reason and Reopen. */
export const ClosedDeal: Story = {
  decorators: [
    withDrawerWorld('/crm?peek=D-12', {
      setup: () => {
        if (mockCrm.deals.find((d) => d.key === 'D-12')?.status !== 'lost')
          throw new Error('D-12 is the lost deal of the mock world');
      },
    }),
  ],
  play: async () => {
    const d = await drawer('Orbital Freight');
    await expect(await d.findByRole('status', { name: 'Deal outcome' })).toHaveTextContent(
      /Lost on .* · Building in-house/,
    );
    await userEvent.click(d.getByRole('button', { name: 'Reopen' }));
    await expect(
      await body().findByRole('menuitem', { name: 'Reopen in Demo' }),
    ).toBeInTheDocument();
  },
};

/** A viewer without `dc:crm.pii` sees masked emails. */
export const MaskedEmails: Story = {
  decorators: [withDrawerWorld('/crm?peek=C-1', { user: 1 })],
  play: async () => {
    const d = await drawer('Kestrel Robotics');
    await expect(await d.findByText(/^j•+@kestrel-robotics\.example$/)).toBeVisible();
  },
};
