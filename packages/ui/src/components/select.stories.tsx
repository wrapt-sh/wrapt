import type { Meta, StoryObj } from '@storybook/react-vite';
import { expect, userEvent, waitFor, within } from 'storybook/test';
import {
  Select,
  SelectContent,
  SelectGroup,
  SelectGroupLabel,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from './select';
import { hasFocusOutline, hasFocusRing, tokenColor } from '../test/story-utils';

const STATUSES = [
  { label: 'Backlog', value: 'backlog' },
  { label: 'To do', value: 'todo' },
  { label: 'In progress', value: 'doing' },
  { label: 'Done', value: 'done' },
];

interface StatusSelectProps {
  label?: string;
  defaultValue?: string;
  invalid?: boolean;
  disabled?: boolean;
}

function StatusSelect({ label = 'Status', defaultValue, invalid, disabled }: StatusSelectProps) {
  return (
    <Select items={STATUSES} {...(defaultValue === undefined ? {} : { defaultValue })}>
      <SelectTrigger
        aria-label={label}
        className="w-48"
        {...(invalid ? { 'aria-invalid': true } : {})}
        {...(disabled ? { disabled } : {})}
      >
        <SelectValue placeholder="Select a status" />
      </SelectTrigger>
      <SelectContent>
        <SelectGroup>
          <SelectGroupLabel>Workflow</SelectGroupLabel>
          {STATUSES.map((item) => (
            <SelectItem key={item.value} value={item.value}>
              {item.label}
            </SelectItem>
          ))}
        </SelectGroup>
      </SelectContent>
    </Select>
  );
}

const meta: Meta = {
  title: 'Components/Select',
  decorators: [
    (Story) => (
      <div className="h-64 w-64 p-3">
        <Story />
      </div>
    ),
  ],
  render: () => <StatusSelect />,
};
export default meta;
type Story = StoryObj;

/** Keyboard: open, arrow and choose, the value is shown; Esc closes and focus returns. */
export const Interaction: Story = {
  play: async ({ canvasElement }) => {
    const body = within(document.body);
    const trigger = within(canvasElement).getByRole('combobox', { name: 'Status' });
    await userEvent.tab();
    await expect(trigger).toHaveFocus();
    await expect(hasFocusRing(trigger)).toBe(true);
    await expect(trigger).toHaveTextContent('Select a status');
    await userEvent.keyboard('{Enter}');
    const list = await body.findByRole('listbox');
    await waitFor(() => expect(list).toBeVisible());
    await userEvent.keyboard('{ArrowDown}');
    // The keyboard-focused item is outlined, not only tinted.
    await waitFor(() => expect(hasFocusOutline(document.activeElement as Element)).toBe(true));
    await expect(document.activeElement).toHaveAttribute('role', 'option');
    await userEvent.keyboard('{Enter}');
    await waitFor(() => expect(body.queryByRole('listbox')).toBeNull());
    await expect(trigger).toHaveTextContent(/^(Backlog|To do)/);
    await expect(trigger).toHaveFocus();

    await userEvent.keyboard('{Enter}');
    await body.findByRole('listbox');
    await userEvent.keyboard('{Escape}');
    await waitFor(() => expect(body.queryByRole('listbox')).toBeNull());
    await expect(trigger).toHaveFocus();
  },
};

/** Left open so axe audits the portaled popup. */
export const Open: Story = {
  render: () => <StatusSelect defaultValue="todo" />,
  play: async ({ canvasElement }) => {
    await userEvent.click(within(canvasElement).getByRole('combobox', { name: 'Status' }));
    const list = await within(document.body).findByRole('listbox');
    await waitFor(() => expect(list).toBeVisible());
    await expect(within(list).getByRole('option', { name: 'To do' })).toHaveAttribute(
      'aria-selected',
      'true',
    );
  },
};

/** Interaction states (closed, focus-visible, disabled) and data states (no value, selected, no options, invalid). */
export const States: Story = {
  render: () => (
    <div className="flex w-64 flex-col gap-3 bg-bg p-3">
      <StatusSelect label="No value" />
      <StatusSelect label="Selected" defaultValue="doing" />
      <StatusSelect label="Disabled" defaultValue="done" disabled />
      <StatusSelect label="Invalid" invalid />
      <Select items={[]}>
        <SelectTrigger aria-label="No options" className="w-48" disabled>
          <SelectValue placeholder="No options" />
        </SelectTrigger>
        <SelectContent>{null}</SelectContent>
      </Select>
    </div>
  ),
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    await expect(canvas.getByRole('combobox', { name: 'Selected' })).toHaveTextContent(
      'In progress',
    );
    await expect(canvas.getByRole('combobox', { name: 'Invalid' })).toHaveAttribute(
      'aria-invalid',
      'true',
    );
    await userEvent.tab();
    await expect(canvas.getByRole('combobox', { name: 'No value' })).toHaveFocus();
    await expect(canvas.getByRole('combobox', { name: 'No options' })).toHaveAttribute(
      'data-disabled',
    );
  },
};

/** An invalid trigger shows the bad border at rest and the accent border (3:1) while it has focus. */
export const InvalidFocus: Story = {
  render: () => <StatusSelect label="Invalid" invalid />,
  play: async ({ canvasElement }) => {
    const trigger = within(canvasElement).getByRole('combobox', { name: 'Invalid' });
    await expect(getComputedStyle(trigger).borderColor).toBe(tokenColor('--bad'));
    await userEvent.tab();
    await expect(trigger).toHaveFocus();
    await expect(trigger).toHaveAttribute('aria-invalid', 'true');
    await expect(getComputedStyle(trigger).borderColor).toBe(tokenColor('--accent'));
    await expect(hasFocusRing(trigger)).toBe(true);
  },
};
