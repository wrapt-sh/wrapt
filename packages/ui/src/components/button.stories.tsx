import type { Meta, StoryObj } from '@storybook/react-vite';
import { Plus } from 'lucide-react';
import { expect, fn, userEvent, within } from 'storybook/test';
import { Icon } from '../glyphs/icon';
import { hasFocusOutline } from '../test/story-utils';
import { Button } from './button';

const renderSpy = fn();

const meta = {
  title: 'Components/Button',
  component: Button,
  args: { children: 'Save', onClick: fn() },
} satisfies Meta<typeof Button>;
export default meta;
type Story = StoryObj<typeof meta>;

export const Default: Story = {};

export const Variants: Story = {
  render: (args) => (
    <div className="flex items-center gap-2 bg-bg p-3">
      <Button {...args}>Default</Button>
      <Button {...args} variant="primary">
        Primary
      </Button>
      <Button {...args} variant="ghost">
        Ghost
      </Button>
    </div>
  ),
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    await expect(canvas.getByRole('button', { name: 'Default' })).toHaveAttribute(
      'data-variant',
      'default',
    );
    await expect(canvas.getByRole('button', { name: 'Primary' })).toHaveAttribute(
      'data-variant',
      'primary',
    );
    await expect(canvas.getByRole('button', { name: 'Ghost' })).toHaveAttribute(
      'data-variant',
      'ghost',
    );
  },
};

export const Sizes: Story = {
  render: (args) => (
    <div className="flex items-center gap-2 bg-bg p-3">
      <Button {...args} size="default">
        Default
      </Button>
      <Button {...args} size="sm">
        Small
      </Button>
      <Button {...args} size="icon" aria-label="Add">
        <Icon icon={Plus} />
      </Button>
      <Button {...args} size="icon-sm" aria-label="Add small">
        <Icon icon={Plus} />
      </Button>
    </div>
  ),
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    const height = (el: HTMLElement) => el.getBoundingClientRect().height;
    await expect(height(canvas.getByRole('button', { name: 'Default' }))).toBe(28);
    await expect(height(canvas.getByRole('button', { name: 'Small' }))).toBe(24);
    await expect(height(canvas.getByRole('button', { name: 'Add' }))).toBe(28);
    await expect(height(canvas.getByRole('button', { name: 'Add small' }))).toBe(24);
  },
};

/** `disabled` makes the button unfocusable and unclickable. */
export const Disabled: Story = {
  args: { disabled: true, children: 'Save' },
  play: async ({ canvasElement, args }) => {
    const button = within(canvasElement).getByRole('button', { name: 'Save' });
    await expect(button).toBeDisabled();
    await userEvent.click(button);
    await expect(args.onClick).not.toHaveBeenCalled();
    await userEvent.tab();
    await expect(button).not.toHaveFocus();
  },
};

/** The `render` prop turns the button into a link while keeping its look. */
export const AsLink: Story = {
  render: (args) => (
    // The Button supplies the link's children.
    // eslint-disable-next-line jsx-a11y/anchor-has-content
    <Button {...args} nativeButton={false} render={<a href="https://app.example/home" />}>
      Go to Home
    </Button>
  ),
  play: async ({ canvasElement }) => {
    const link = within(canvasElement).getByRole('link', { name: 'Go to Home' });
    await expect(link).toHaveAttribute('href', 'https://app.example/home');
    await expect(link).toHaveAttribute('data-slot', 'button');
  },
};

/**
 * Interaction states. Hover and pressed are shown with the same classes the real hover applies,
 * because a story cannot hold the pointer over several buttons at once; focus-visible is real
 * (the play function tabs to the first button).
 */
export const States: Story = {
  render: (args) => (
    <div className="grid grid-cols-[repeat(5,max-content)] items-center gap-2 bg-bg p-3">
      {(['default', 'primary', 'ghost'] as const).flatMap((variant) => [
        <Button key={`${variant}-d`} {...args} variant={variant}>
          {variant} default
        </Button>,
        <Button
          key={`${variant}-h`}
          {...args}
          variant={variant}
          className={
            variant === 'primary'
              ? 'border-primary-hover bg-primary-hover'
              : variant === 'ghost'
                ? 'bg-hover text-fg'
                : 'bg-hover'
          }
        >
          {variant} hover
        </Button>,
        <Button key={`${variant}-f`} {...args} variant={variant}>
          {variant} focus
        </Button>,
        <Button
          key={`${variant}-a`}
          {...args}
          variant={variant}
          className={
            variant === 'primary'
              ? 'border-primary-hover bg-primary-hover'
              : variant === 'ghost'
                ? 'bg-hover text-fg'
                : 'bg-hover'
          }
        >
          {variant} pressed
        </Button>,
        <Button key={`${variant}-x`} {...args} variant={variant} disabled>
          {variant} disabled
        </Button>,
      ])}
    </div>
  ),
  play: async ({ canvasElement }) => {
    await userEvent.tab();
    const first = within(canvasElement).getByRole('button', { name: 'default default' });
    await expect(first).toHaveFocus();
    await expect(first.matches(':focus-visible')).toBe(true);
  },
};

/** Every variant shows a visible focus outline when reached by keyboard (the base rule must not be overridden). */
export const KeyboardFocus: Story = {
  render: (args) => (
    <div className="flex items-center gap-2 bg-bg p-3">
      <Button {...args}>Default</Button>
      <Button {...args} variant="primary">
        Primary
      </Button>
      <Button {...args} variant="ghost">
        Ghost
      </Button>
      <Button {...args} size="icon" aria-label="Add">
        <Icon icon={Plus} />
      </Button>
    </div>
  ),
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    for (const name of ['Default', 'Primary', 'Ghost', 'Add']) {
      await userEvent.tab();
      const button = canvas.getByRole('button', { name });
      await expect(button).toHaveFocus();
      await expect(hasFocusOutline(button)).toBe(true);
    }
  },
};

/** A disabled link-button is inert: not tabbable, no click, no Enter or Space, `aria-disabled`, no navigation. */
export const DisabledLink: Story = {
  render: (args) => (
    <div className="flex items-center gap-2 bg-bg p-3">
      <Button {...args}>Before</Button>
      {/* The Button supplies the link's children. */}
      {/* eslint-disable-next-line jsx-a11y/anchor-has-content */}
      <Button {...args} nativeButton={false} render={<a href="#disabled-target" />} disabled>
        Go to Home
      </Button>
      <Button {...args}>After</Button>
    </div>
  ),
  play: async ({ canvasElement, args }) => {
    const canvas = within(canvasElement);
    const link = canvasElement.querySelector<HTMLElement>('[data-slot="button"]:not(button)');
    if (link === null) throw new Error('disabled link-button not rendered');
    await expect(link).toHaveAttribute('aria-disabled', 'true');
    await expect(link).toHaveAttribute('data-disabled');
    await expect(getComputedStyle(link).opacity).toBe('0.5');
    await expect(getComputedStyle(link).cursor).toBe('default');

    // Tab skips it: Before, then After.
    await userEvent.tab();
    await expect(canvas.getByRole('button', { name: 'Before' })).toHaveFocus();
    await userEvent.tab();
    await expect(canvas.getByRole('button', { name: 'After' })).toHaveFocus();

    // Click and keyboard activation do nothing, even when focus is forced onto it.
    await userEvent.click(link);
    link.focus();
    await userEvent.keyboard('{Enter}');
    await userEvent.keyboard(' ');
    await expect(args.onClick).not.toHaveBeenCalled();
    await expect(window.location.hash).toBe('');
  },
};

/** A disabled link-button never runs handlers that sit on the render element, and stays out of the tab order. */
export const DisabledLinkRenderHandlers: Story = {
  render: () => (
    <div className="flex items-center gap-2 bg-bg p-3">
      <Button>Before</Button>
      {/* The Button supplies the link's children. */}
      <Button
        nativeButton={false}
        // eslint-disable-next-line jsx-a11y/anchor-has-content
        render={<a href="#x" onClick={renderSpy} onKeyDown={renderSpy} tabIndex={0} />}
        disabled
      >
        Go to X
      </Button>
      <Button>After</Button>
    </div>
  ),
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    renderSpy.mockClear();
    const link = canvasElement.querySelector<HTMLElement>('[data-slot="button"]:not(button)');
    if (link === null) throw new Error('disabled link-button not rendered');
    await expect(link).toHaveAttribute('tabindex', '-1');
    await expect(link).not.toHaveAttribute('href');
    await expect(link).toHaveAttribute('role', 'link');
    await expect(link).toHaveAttribute('aria-disabled', 'true');
    await userEvent.tab();
    await expect(canvas.getByRole('button', { name: 'Before' })).toHaveFocus();
    await userEvent.tab();
    await expect(canvas.getByRole('button', { name: 'After' })).toHaveFocus();
    await userEvent.pointer({ keys: '[MouseMiddle]', target: link });
    await expect(window.location.hash).toBe('');
    await userEvent.click(link);
    link.focus();
    await userEvent.keyboard('{Enter}');
    await userEvent.keyboard(' ');
    await expect(renderSpy).not.toHaveBeenCalled();
    await expect(window.location.hash).toBe('');
  },
};
