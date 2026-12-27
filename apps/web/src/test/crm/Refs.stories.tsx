import type { Meta, StoryObj } from '@storybook/react-vite';
import { expect, within } from 'storybook/test';
import { modules } from '@/modules';
import { seedMockCrmInbox } from '@/mocks/inbox';
import { seedMockCrmProposals } from '@/mocks/review';
import { withDrawerWorld } from './drawer-world';
import { withCrmSlot, withCrmWorld } from './story-world';

const must = <T,>(value: T | undefined): T => {
  if (value === undefined) throw new Error('CRM slot missing');
  return value;
};
const crm = modules.find((m) => m.id === 'crm');
const ref = (prefix: string) => crm?.refs.find((r) => r.prefix === prefix);
const CompanyHoverCard = must(ref('C')?.HoverCard);
const PersonHoverCard = must(ref('P')?.HoverCard);
const DealHoverCard = must(ref('D')?.HoverCard);
const CrmFieldProposal = must(crm?.proposals['crm.field']);
const CrmDealCloseProposal = must(crm?.proposals['crm.deal_close']);
const CrmCreateProposal = must(crm?.proposals['crm.create']);

/* The CRM's reference surfaces: hover cards, Inbox renderers, review previews. */

const meta = {
  title: 'CRM/References',
  parameters: { layout: 'fullscreen' },
} satisfies Meta;
export default meta;

type Story = StoryObj<typeof meta>;

const body = () => within(document.body);

const Frame = ({ children }: { children: React.ReactNode }) => (
  <main className="min-h-40 bg-bg p-6 text-fg">
    <div className="w-[640px] max-w-full rounded-md border border-line bg-surface p-4">
      {children}
    </div>
  </main>
);

export const CompanyCard: Story = {
  decorators: [
    withCrmSlot(
      <Frame>
        <CompanyHoverCard refId="C-6" />
      </Frame>,
    ),
  ],
  play: async () => {
    const card = within(await body().findByRole('article', { name: 'Company Halcyon Pay' }));
    await expect(card.getByText('Stage').nextSibling).toHaveTextContent('Demo');
    await expect(card.getByText('Next action').nextSibling).toHaveTextContent('Follow-up');
  },
};

export const PersonCard: Story = {
  decorators: [
    withCrmSlot(
      <Frame>
        <PersonHoverCard refId="P-1" />
      </Frame>,
    ),
  ],
  play: async () => {
    const card = within(await body().findByRole('article', { name: 'Person Jonas Weber' }));
    await expect(card.getByText('Kestrel Robotics')).toBeVisible();
  },
};

export const DealCard: Story = {
  decorators: [
    withCrmSlot(
      <Frame>
        <DealHoverCard refId="D-8" />
      </Frame>,
    ),
  ],
  play: async () => {
    const card = within(await body().findByRole('article', { name: 'Deal Northwind Logistics' }));
    await expect(card.getByText('Value').nextSibling).toHaveTextContent('/mo');
  },
};

/** The person peek: a compact card with the link to the contact page. */
export const PersonPeek: Story = {
  decorators: [withDrawerWorld('/crm?peek=P-1')],
  play: async () => {
    const peek = within(await body().findByRole('dialog'));
    await expect(await peek.findByRole('link', { name: 'Open contact page' })).toBeVisible();
  },
};

/** Maya's Inbox with the three CRM item types. */
export const Inbox: Story = {
  decorators: [
    withCrmWorld('/inbox', {
      setup: () => {
        seedMockCrmInbox();
      },
    }),
  ],
  play: async () => {
    await expect(await body().findByRole('button', { name: 'Add' })).toBeVisible();
    await expect(await body().findByRole('button', { name: 'Not relevant' })).toBeVisible();
    await expect(
      (await body().findAllByRole('link', { name: 'Open deal' })).length,
    ).toBeGreaterThanOrEqual(2);
  },
};

/** The review queue on a `crm.field` proposal: old to new, source, quote, confidence. */
export const FieldProposal: Story = {
  decorators: [
    withCrmSlot(
      <Frame>
        <CrmFieldProposal id="PC-19" />
      </Frame>,
      {
        setup: () => {
          seedMockCrmProposals();
        },
      },
    ),
  ],
  play: async () => {
    const frame = within(await body().findByRole('region', { name: 'Profile change' }));
    await expect(await frame.findByText('85 sales and account staff')).toBeVisible();
  },
};

export const DealCloseProposal: Story = {
  decorators: [
    withCrmSlot(
      <Frame>
        <CrmDealCloseProposal id="PC-20" />
      </Frame>,
      {
        setup: () => {
          seedMockCrmProposals();
        },
      },
    ),
  ],
  play: async () => {
    const frame = within(await body().findByRole('region', { name: 'Deal close' }));
    await expect(await frame.findByText('No budget this year')).toBeVisible();
  },
};

export const CreateProposal: Story = {
  decorators: [
    withCrmSlot(
      <Frame>
        <CrmCreateProposal id="PC-21" />
      </Frame>,
      {
        setup: () => {
          seedMockCrmProposals();
        },
      },
    ),
  ],
  play: async () => {
    const frame = within(await body().findByRole('region', { name: 'New record' }));
    await expect(await frame.findByText('Cobalt Works')).toBeVisible();
  },
};
