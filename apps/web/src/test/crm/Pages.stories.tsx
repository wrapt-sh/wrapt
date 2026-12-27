import type { Meta, StoryObj } from '@storybook/react-vite';
import { expect, within } from 'storybook/test';
import { mockCrm } from '@/mocks/crm';
import { withDrawerWorld } from './drawer-world';

/* The company page, its timeline and the two lists over the mock CRM world (fictional data). */

const meta = {
  title: 'CRM/Pages',
  parameters: { layout: 'fullscreen' },
} satisfies Meta;
export default meta;

type Story = StoryObj<typeof meta>;

const body = () => within(document.body);

/** Kestrel Robotics at page width: two columns, the sections and timeline beside the Properties. */
export const CompanyPage: Story = {
  decorators: [withDrawerWorld('/crm/companies/C-1')],
  play: async () => {
    await expect(await body().findByRole('heading', { name: 'Kestrel Robotics' })).toBeVisible();
    await expect(await body().findByRole('heading', { name: 'Timeline' })).toBeVisible();
    await expect(await body().findByText('Company created')).toBeVisible();
  },
};

/** The timeline with a private meeting, the hidden count and Load more. */
export const CompanyTimeline: Story = {
  decorators: [
    withDrawerWorld('/crm/companies/C-1', {
      setup: () => {
        mockCrm.timeline.push({
          id: '0192f3c0-0000-7000-8700-000000000001',
          company: 'C-1',
          deal: 'D-1',
          kind: 'meeting.held',
          occurred_at: '2026-10-26T10:00:00.000Z',
          payload: { private: true, title: 'Private meeting' },
          source_module: 'meetings',
          subject_ref: 'M-44',
          group: 'meeting',
        } as never);
        const signalItems = [
          ['web.day', 'web', 'Kestrel Robotics visited the pricing page 4 times'],
          ['product.week', 'product', '12 weekly active users on the workspace'],
          ['revenue.movement', 'revenue', 'Expansion +$1,500 MRR'],
          ['ab.exposure', 'ab', 'Saw AB-14 variant B (annual default)'],
        ] as const;
        signalItems.forEach(([kind, group, text], n) => {
          mockCrm.timeline.push({
            id: `0192f3c0-0000-7000-8700-${String(n + 90).padStart(12, '0')}`,
            company: 'C-1',
            deal: null,
            kind,
            occurred_at: `2026-10-${String(27 - n)}T09:00:00.000Z`,
            payload: {},
            source_module: group,
            subject_ref: null,
            group,
            text,
          });
        });
        for (let n = 0; n < 24; n += 1)
          mockCrm.timeline.push({
            id: `0192f3c0-0000-7000-8700-${String(n + 10).padStart(12, '0')}`,
            company: 'C-1',
            deal: 'D-1',
            kind: 'task.created',
            occurred_at: `2026-10-${String(1 + (n % 15)).padStart(2, '0')}T08:00:00.000Z`,
            payload: { title: `Task ${String(n)}` },
            source_module: 'tasks',
            subject_ref: null,
            group: 'task',
          } as never);
      },
    }),
  ],
  play: async () => {
    await expect(await body().findByText('Private meeting')).toBeVisible();
    await expect(await body().findByText('1 item hidden')).toBeVisible();
    await expect(await body().findByText('Expansion +$1,500 MRR')).toBeVisible();
    await expect(
      await body().findByText('Kestrel Robotics visited the pricing page 4 times'),
    ).toBeVisible();
    await expect(await body().findByRole('button', { name: 'Load more' })).toBeVisible();
  },
};

/** The Companies table with its views and filter. */
export const CompaniesList: Story = {
  decorators: [withDrawerWorld('/crm/companies')],
  play: async () => {
    const table = await body().findByRole('table', { name: 'Companies' });
    await expect(await within(table).findByText('Kestrel Robotics')).toBeVisible();
    await expect(body().getByRole('group', { name: 'View' })).toBeVisible();
  },
};

/** The Signals column ("New" or the total), "$X MRR" in Value and the Customers view. */
export const CompaniesSignalsAndCustomers: Story = {
  decorators: [withDrawerWorld('/crm/companies?view=customers')],
  play: async () => {
    const table = await body().findByRole('table', { name: 'Companies' });
    await expect(await within(table).findByText('Pinecrest Games')).toBeVisible();
    await expect(within(table).getByRole('columnheader', { name: 'Signals' })).toBeVisible();
    await expect(within(table).getAllByText('MRR').length).toBeGreaterThan(0);
    await expect(body().getByRole('button', { name: 'Customers' })).toHaveAttribute(
      'aria-pressed',
      'true',
    );
  },
};

/** The Contacts table. */
export const ContactsList: Story = {
  decorators: [withDrawerWorld('/crm/people')],
  play: async () => {
    const table = await body().findByRole('table', { name: 'Contacts' });
    await expect(await within(table).findByText('Jonas Weber')).toBeVisible();
    await expect(await within(table).findByText('jonas@kestrel-robotics.example')).toBeVisible();
  },
};

/** Contacts for a viewer without the PII class: masked addresses. */
export const ContactsMasked: Story = {
  decorators: [withDrawerWorld('/crm/people', { user: 1 })],
  play: async () => {
    await expect(await body().findByText('j•••@kestrel-robotics.example')).toBeVisible();
  },
};
