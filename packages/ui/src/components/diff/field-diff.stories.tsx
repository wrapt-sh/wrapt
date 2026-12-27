import type { Meta, StoryObj } from '@storybook/react-vite';
import { expect, within } from 'storybook/test';
import { FieldDiff, type FieldDiffRow } from './field-diff';

const meta = {
  title: 'Components/FieldDiff',
  component: FieldDiff,
  decorators: [
    (Story) => (
      <div className="max-w-5xl bg-surface p-5">
        <Story />
      </div>
    ),
  ],
} satisfies Meta<typeof FieldDiff>;
export default meta;
type Story = StoryObj<typeof meta>;

const row: FieldDiffRow = {
  field: 'name',
  label: 'Company name',
  value_type: 'text',
  before: 'Acme',
  after: 'Acme Labs',
  confidence: 0.83,
};

export const Text: Story = {
  args: { rows: [row] },
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    await expect(canvas.getByRole('table', { name: 'Proposed field changes' })).toBeVisible();
    await expect(canvasElement.querySelector('del')).toHaveTextContent('removed: − Acme');
    await expect(canvasElement.querySelector('ins')).toHaveTextContent('added: + Acme Labs');
  },
};

export const Number: Story = {
  args: {
    rows: [
      { ...row, field: 'seats', label: 'Seats', value_type: 'number', before: 1000, after: 1250 },
    ],
  },
};

export const Enum: Story = {
  args: {
    rows: [
      {
        ...row,
        field: 'stage',
        label: 'Stage',
        value_type: 'enum',
        before: 'Trial',
        after: 'Customer',
      },
    ],
  },
};

export const People: Story = {
  args: {
    rows: [
      {
        ...row,
        field: 'owners',
        label: 'Owners',
        value_type: 'people',
        before: ['user-maya'],
        after: ['user-jo'],
      },
    ],
    renderPerson: (id) => (
      <span className="rounded-xs bg-sunken px-1 text-fg">
        {id === 'user-maya' ? 'Maya' : 'Jo'}
      </span>
    ),
  },
};

export const Refs: Story = {
  args: {
    rows: [
      {
        ...row,
        field: 'tasks',
        label: 'Related tasks',
        value_type: 'refs',
        before: ['T-204'],
        after: ['T-205'],
      },
    ],
    renderRef: (ref) => (
      <a className="rounded-xs bg-accent-soft px-1 text-accent-ink underline" href={`/r/${ref}`}>
        {ref}
      </a>
    ),
  },
};

export const List: Story = {
  args: {
    rows: [
      {
        ...row,
        field: 'tags',
        label: 'Tags',
        value_type: 'list',
        before: ['Customer', 'Legacy', 3],
        after: ['Customer', 'Expansion', 3],
      },
    ],
  },
  play: async ({ canvasElement }) => {
    await expect(canvasElement.querySelector('del')).toHaveTextContent('− Legacy');
    await expect(canvasElement.querySelector('ins')).toHaveTextContent('+ Expansion');
  },
};

export const Date: Story = {
  args: {
    rows: [
      {
        ...row,
        field: 'renewal',
        label: 'Renewal date',
        value_type: 'date',
        before: '2026-10-24',
        after: '2026-11-24',
      },
    ],
  },
};

export const Money: Story = {
  args: {
    rows: [
      {
        ...row,
        field: 'arr',
        label: 'Annual revenue',
        value_type: 'money',
        before: { amount: 12000, currency: 'USD' },
        after: { amount: '15000', currency: 'USD' },
      },
    ],
  },
};

export const Edited: Story = {
  args: {
    rows: [
      { ...row, edited: true, proposed: 'Acme Incorporated' },
      {
        ...row,
        field: 'alias',
        label: 'Alias',
        before: '',
        after: 'Acme',
        edited: true,
        proposed: null,
      },
    ],
  },
  play: async ({ canvasElement }) => {
    await expect(within(canvasElement).getAllByText('Edited by reviewer')).toHaveLength(2);
    await expect(within(canvasElement).getByText('Acme Incorporated')).toBeVisible();
  },
};

export const EmptyBefore: Story = {
  args: { rows: [{ ...row, before: null }] },
  play: async ({ canvasElement }) => {
    await expect(within(canvasElement).getByText('Empty')).toBeVisible();
    await expect(canvasElement.querySelector('del')).toBeNull();
  },
};

export const WithSource: Story = {
  args: {
    rows: [
      {
        ...row,
        source: {
          label: 'Company site',
          url: 'https://acme.example/about',
          ref: 'N-8',
          quote: 'Our company is now called Acme Labs.',
        },
      },
    ],
  },
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    const link = canvas.getByRole('link', { name: 'Company site' });
    await expect(link).toHaveAttribute('rel', 'noopener noreferrer nofollow');
    await expect(canvas.getByText('N-8')).toBeVisible();
    await expect(canvasElement.querySelector('blockquote')).toHaveTextContent('Acme Labs');
  },
};
