import type { Meta, StoryObj } from '@storybook/react-vite';
import { useState } from 'react';
import { expect, fn, userEvent, waitFor, within } from 'storybook/test';
import { createFixtureServices } from '@/test/fixtures/services';
import { withShell } from '@/test/with-shell';
import Palette from './Palette';

const body = () => within(document.body);
const input = () => body().findByRole('combobox', { name: 'Search or run a command' });
const activeOption = (box: HTMLElement) => {
  const id = box.getAttribute('aria-activedescendant');
  return id ? document.getElementById(id) : null;
};

const meta = {
  title: 'Shell/Palette',
  component: Palette,
  parameters: { layout: 'fullscreen' },
  args: { onClose: fn() },
  decorators: [
    // Search answers after 400 ms, as a slow server would (the selection must hold meanwhile).
    withShell({
      services: createFixtureServices({
        role: 'admin',
        searchDelayMs: 400,
      }),
    }),
  ],
} satisfies Meta<typeof Palette>;
export default meta;

type Story = StoryObj<typeof meta>;

/** SHL-FR-10, 11: the input has focus; with nothing typed, "Go to" lists the navigation. */
export const EmptyQuery: Story = {
  play: async () => {
    const box = await input();
    await waitFor(() => expect(box).toHaveFocus());
    await expect(box).toHaveAttribute('aria-expanded', 'true');
    await expect(await body().findByRole('group', { name: 'Go to' })).toBeVisible();
    await expect(body().getByRole('option', { name: /Go to Loops/ })).toBeVisible();
    await waitFor(() => expect(activeOption(box)).toHaveTextContent('Go to Home'));
  },
};

/** SHL-FR-13: local matches at once; entities from the search provider merge in later. */
export const Typing: Story = {
  play: async () => {
    const box = await input();
    await userEvent.type(box, 'inbox');
    await expect(await body().findByRole('option', { name: /Go to Inbox/ })).toBeVisible();
    await waitFor(() => expect(activeOption(box)).toHaveTextContent('Go to Inbox'));
  },
};

/** SHL-FR-13: server results arrive after 400 ms; the selected row stays selected. */
export const AsyncResults: Story = {
  play: async () => {
    const box = await input();
    await userEvent.type(box, 'thread');
    // Local matches are there at once; the server's task group is not.
    await expect(await body().findByRole('option', { name: /Go to Threads/ })).toBeVisible();
    await expect(body().queryByRole('group', { name: 'Tasks' })).toBeNull();
    // Off the first row and back: the selection is the person's own.
    await userEvent.keyboard('{ArrowDown}{ArrowUp}');
    const picked = activeOption(box)?.textContent;
    await expect(picked).toContain('Go to Threads');
    await expect(
      await body().findByRole('group', { name: 'Tasks' }, { timeout: 3000 }),
    ).toBeVisible();
    await expect(activeOption(box)?.textContent).toBe(picked);
    await waitFor(
      async () => {
        await expect(document.querySelector('[data-slot="command-status"]')).toHaveTextContent(
          /results/,
        );
      },
      { timeout: 3000 },
    );
  },
};

/** SHL-FR-15: a command with children opens a page; the placeholder and the breadcrumb change. */
export const SubPage: Story = {
  play: async () => {
    const box = await input();
    await userEvent.type(box, '>assign');
    await waitFor(() => expect(activeOption(box)).toHaveTextContent('Assign to…'));
    await userEvent.keyboard('{Enter}');
    await waitFor(() => expect(box).toHaveAttribute('placeholder', 'Assign to…'));
    await expect(body().getByRole('navigation', { name: 'Palette path' })).toHaveTextContent(
      'Commands›Assign to',
    );
    await waitFor(() => expect(body().getAllByRole('option').length).toBeGreaterThan(5));
    await expect(body().getAllByRole('option').length).toBeLessThan(60);
    await expect(body().getAllByRole('option')[0]).toHaveAttribute('aria-setsize', '120');
  },
};

/** SHL-FR-15: a leading `>` limits the list to commands. */
export const CommandsMode: Story = {
  play: async () => {
    const box = await input();
    await userEvent.type(box, '>');
    await expect(await body().findByRole('group', { name: 'Commands' })).toBeVisible();
    await expect(body().queryByRole('group', { name: 'Go to' })).toBeNull();
    await expect(body().getByRole('option', { name: /Switch theme…/ })).toBeVisible();
  },
};

/** SHL-FR-12, 21: a restricted ref reads "C-41 · no access". */
export const RestrictedRef: Story = {
  decorators: [withShell({ services: createFixtureServices({ role: 'member' }) })],
  play: async () => {
    const box = await input();
    await userEvent.type(box, 'c-41');
    await expect(await body().findByRole('option', { name: /C-41 · no access/ })).toBeVisible();
  },
};

function NarrowScreen() {
  const [screen, setScreen] = useState<HTMLElement | null>(null);
  return (
    // A 390 px "phone" whose transform is the containing block of the fixed dialog parts.
    <div
      ref={setScreen}
      className="relative h-150 w-97.5 overflow-hidden bg-bg shadow-[0_0_0_1px_var(--line-2)] [transform:translateZ(0)]"
    >
      {screen && <Palette onClose={fn()} container={screen} />}
    </div>
  );
}

/** Below 600 px the palette is full screen. */
export const Phone390: Story = {
  parameters: { layout: 'centered' },
  render: () => <NarrowScreen />,
  play: async () => {
    const dialog = await body().findByRole('dialog', { name: 'Command palette' });
    await waitFor(() => expect(dialog.getBoundingClientRect().width).toBe(390));
    const box = await input();
    await userEvent.type(box, 'kestrel');
    await expect(
      await body().findByRole('group', { name: 'Tasks' }, { timeout: 3000 }),
    ).toBeVisible();
  },
};
