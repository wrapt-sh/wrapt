import type { Meta, StoryObj } from '@storybook/react-vite';
import { expect, userEvent, within } from 'storybook/test';
import { tokenColor } from '../test/story-utils';
import { Input } from './input';

const meta = { title: 'Components/Input', component: Input } satisfies Meta<typeof Input>;
export default meta;
type Story = StoryObj<typeof meta>;

function Labelled({
  id,
  label,
  message,
  ...props
}: React.ComponentProps<typeof Input> & { id: string; label: string; message?: string }) {
  return (
    <div className="flex w-64 flex-col gap-1.25">
      <label htmlFor={id} className="text-sm font-medium text-fg-2">
        {label}
      </label>
      <Input id={id} aria-describedby={message ? `${id}-msg` : undefined} {...props} />
      {message ? (
        <p id={`${id}-msg`} className="text-sm text-bad-ink">
          {message}
        </p>
      ) : null}
    </div>
  );
}

export const Default: Story = {
  render: () => <Labelled id="email" label="Work email" placeholder="name@company.example" />,
  play: async ({ canvasElement }) => {
    // The label is associated with the input.
    const input = within(canvasElement).getByLabelText('Work email');
    await expect(input.tagName).toBe('INPUT');
    await userEvent.type(input, 'ada@company.example');
    await expect(input).toHaveValue('ada@company.example');
  },
};

/** Focus shows the accent border and the focus ring shadow. */
export const Focus: Story = {
  render: () => <Labelled id="focus" label="Name" placeholder="Ada Lovelace" />,
  play: async ({ canvasElement }) => {
    const input = within(canvasElement).getByLabelText('Name');
    await expect(getComputedStyle(input).borderColor).not.toBe(tokenColor('--accent'));
    await userEvent.click(input);
    await expect(input).toHaveFocus();
    await expect(getComputedStyle(input).borderColor).toBe(tokenColor('--accent'));
    await expect(getComputedStyle(input).boxShadow).not.toBe('none');
  },
};

/** `aria-invalid` turns the border to the bad colour; the message is in the bad ink. */
export const Invalid: Story = {
  render: () => (
    <Labelled
      id="invalid"
      label="Work email"
      defaultValue="ada@"
      aria-invalid
      message="Enter a full email address."
    />
  ),
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    const input = canvas.getByLabelText('Work email');
    await expect(input).toHaveAttribute('aria-invalid', 'true');
    await expect(getComputedStyle(input).borderColor).toBe(tokenColor('--bad'));
    await expect(input).toHaveAccessibleDescription('Enter a full email address.');
    await expect(getComputedStyle(canvas.getByText('Enter a full email address.')).color).toBe(
      tokenColor('--bad-ink'),
    );
  },
};

/** An invalid input shows the bad border at rest and the accent border (3:1) while it has focus. */
export const InvalidFocus: Story = {
  render: () => (
    <Labelled
      id="invalid-focus"
      label="Work email"
      defaultValue="ada@"
      aria-invalid
      message="Enter a full email address."
    />
  ),
  play: async ({ canvasElement }) => {
    const input = within(canvasElement).getByLabelText('Work email');
    await expect(getComputedStyle(input).borderColor).toBe(tokenColor('--bad'));
    await userEvent.tab();
    await expect(input).toHaveFocus();
    await expect(input).toHaveAttribute('aria-invalid', 'true');
    await expect(getComputedStyle(input).borderColor).toBe(tokenColor('--accent'));
    await expect(getComputedStyle(input).boxShadow).not.toBe('none');
  },
};

export const States: Story = {
  render: () => (
    <div className="grid grid-cols-2 gap-4 bg-bg p-3">
      <Labelled id="s-empty" label="Empty, with placeholder" placeholder="Search tasks" />
      <Labelled id="s-filled" label="Filled" defaultValue="Fix login redirect" />
      <Labelled id="s-hover" label="Hover" defaultValue="Hover me" />
      <Labelled id="s-focus" label="Focus-visible" defaultValue="Focused by the story" />
      <Labelled id="s-disabled" label="Disabled" defaultValue="Locked" disabled />
      <Labelled id="s-readonly" label="Read-only" defaultValue="TH-42" readOnly />
      <Labelled
        id="s-invalid"
        label="Invalid, with message"
        defaultValue="x"
        aria-invalid
        message="Use at least 3 characters."
      />
    </div>
  ),
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    await userEvent.hover(canvas.getByLabelText('Hover'));
    canvas.getByLabelText('Focus-visible').focus();
    await expect(canvas.getByLabelText('Disabled')).toBeDisabled();
    await expect(canvas.getByLabelText('Read-only')).toHaveAttribute('readonly');
  },
};
