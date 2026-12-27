import type { Meta, StoryObj } from '@storybook/react-vite';
import { expect, fireEvent, userEvent, waitFor, within } from 'storybook/test';
import { mockCrm } from '@/mocks/crm';
import { withCrmWorld } from './story-world';

/* The Pipeline tab over the mock CRM world (fictional data): the real route tree. */

const meta = {
  title: 'CRM/Board',
  parameters: { layout: 'fullscreen' },
} satisfies Meta;
export default meta;

type Story = StoryObj<typeof meta>;

const body = () => within(document.body);
const column = async (name: string) => within(await body().findByRole('region', { name }));

/** The six columns of the mockup, with counts, totals and the cards by company name. */
export const Pipeline: Story = {
  decorators: [withCrmWorld('/crm')],
  play: async () => {
    await expect(await body().findByRole('group', { name: 'Kestrel Robotics' })).toBeVisible();
    await expect(body().getByRole('heading', { name: 'Inbound 3' })).toBeVisible();
    await expect(
      (await column('Pilot')).getByRole('group', { name: 'Northwind Logistics' }),
    ).toBeVisible();
    await expect((await column('Lost')).getByText('Building in-house')).toBeVisible();
  },
};

/** Signals and MRR on the cards: the `.sig` line of a new signal and "N paid seats · $X MRR". */
export const SignalsAndRevenue: Story = {
  decorators: [withCrmWorld('/crm')],
  play: async () => {
    const kestrel = await body().findByRole('group', { name: 'Kestrel Robotics' });
    await expect(
      await within(kestrel).findByText('Pricing page 3× and docs quickstart this week, 3 people'),
    ).toBeVisible();
    const northwind = (await column('Pilot')).getByRole('group', { name: 'Northwind Logistics' });
    await expect(await within(northwind).findByText('24 paid seats · $1,440 MRR')).toBeVisible();
    await expect(
      within(northwind).getByText(/Workspace northwind: 31 weekly active users/),
    ).toBeVisible();
  },
};

/** A card moved through its Actions menu (the way that does not need dragging). */
export const MoveWithTheMenu: Story = {
  decorators: [withCrmWorld('/crm')],
  play: async () => {
    await fireEvent.contextMenu(await body().findByRole('group', { name: 'Kestrel Robotics' }));
    await userEvent.click(await body().findByRole('menuitem', { name: /^Stage/ }));
    const picker = await body().findByRole('dialog', { name: 'Stage' });
    await userEvent.click(within(picker).getByRole('option', { name: 'Contacted' }));
    await waitFor(async () => {
      await expect(
        (await column('Contacted')).getByRole('group', { name: 'Kestrel Robotics' }),
      ).toBeVisible();
    });
  },
};

/** A drop on Lost asks why. */
export const LostReason: Story = {
  decorators: [withCrmWorld('/crm')],
  play: async () => {
    await fireEvent.contextMenu(await body().findByRole('group', { name: 'Quillstack' }));
    await userEvent.click(await body().findByRole('menuitem', { name: /^Stage/ }));
    const picker = await body().findByRole('dialog', { name: 'Stage' });
    await userEvent.click(within(picker).getByRole('option', { name: 'Lost' }));
    const dialog = await body().findByRole('dialog', { name: /Why was Quillstack lost/ });
    await waitFor(async () => {
      await expect(
        within(dialog).getByRole('button', { name: 'No budget this year' }),
      ).toBeVisible();
    });
    await expect(within(dialog).getByRole('button', { name: 'Skip' })).toBeVisible();
  },
};

/** A column with another page ends with "Show more". */
export const ShowMore: Story = {
  decorators: [
    withCrmWorld('/crm', {
      setup: () => {
        mockCrm.boardLimit = 1;
      },
    }),
  ],
  play: async () => {
    const inbound = await column('Inbound');
    await userEvent.click(await inbound.findByRole('button', { name: 'Show more' }));
    await waitFor(async () => {
      await expect(body().getByRole('heading', { name: 'Inbound 3' })).toBeVisible();
    });
  },
};
